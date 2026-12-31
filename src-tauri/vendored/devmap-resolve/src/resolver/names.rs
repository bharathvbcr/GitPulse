//! `Resolver::resolve_name`: the one owner of "which declaration does this
//! name mean here" for the JVM family
//! (`docs/devmap/design/jvm-scope-import-model.md`, sections 3.1 and 3.3, and
//! `docs/devmap/design/cstyle-import-using-lookup-rules.md`, §10.2–§10.3).

use super::jvm_tables::is_type_kind;
use super::*;
use std::collections::HashSet;

/// What a name resolves to at a site.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NameVerdict {
    /// A parameter, local, closure, or in-scope Java type parameter: never a
    /// repository declaration.
    Local,
    /// One declaration.
    Decl(DeclId),
    /// The same qualified name declared in several files or as overloads.
    Overloads(Vec<DeclId>),
    /// An import or default import naming a type outside the index.
    External(String),
    /// An unindexed star import, an unresolved supertype, or a fact the
    /// extractor does not emit could supply the name: abstain.
    MaybeExternal,
    /// Two declarations at the same rank: abstain.
    Ambiguous(Vec<DeclId>),
    /// No scope names it.
    Unbound,
    /// This family has no model here; the caller keeps its legacy path.
    Unmodelled,
}

/// Which route supplied a Java declaration; see [`Resolver::java_route_of`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum JavaRoute {
    /// A member or nested type of the enclosing types or their supertypes.
    EnclosingChain,
    /// A single or on-demand import; the path it was written with
    /// (`a.B.m`, or `a.B.*` for an on-demand one).
    Import(String),
    /// The file's own package.
    SamePackage,
}

/// Which namespace a name is looked up in. `Value` also admits a type name,
/// which is a constructor call there.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Namespace {
    Type,
    Value,
    /// A bare *method* name, as Java spells a call (JLS 15.12.1): only methods
    /// are candidates, a variable never shadows one, and the routes are the
    /// enclosing-type chain and static imports.
    Method,
}

/// Where a name is written: the file, its language, the enclosing symbol, the
/// byte offset of the use, and whether it is the callee of a call.
#[derive(Debug, Clone, Copy)]
pub struct NameSite<'a> {
    pub file: &'a str,
    pub language: &'a str,
    pub enclosing: Option<&'a str>,
    pub byte_offset: usize,
    pub call: bool,
}

/// The memo key: the lexical scope is the innermost enclosing type's row (or
/// none), which fixes the whole chain above it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) struct MemoKey {
    file: String,
    scope: Option<usize>,
    name: String,
    namespace: Namespace,
    star_fallback: bool,
    check_ext_super_types: bool,
}

/// Most member lookups and supertypes one name lookup may hold open at once.
/// [`INHERITANCE_DEPTH_MAX`] bounds one walk; resolving a supertype's own name
/// can start another inside it.
const NAME_DEPTH_MAX: usize = 256;

/// A memoised verdict, with what decides whether it holds at the depth it is
/// read from.
///
/// The memo is shared by every thread, and the same name can be asked for on
/// its own or from deep inside another lookup, where the bound leaves it less
/// room. A verdict stored without that would make the graph depend on which
/// question came first.
#[derive(Debug, Clone)]
pub(super) enum MemoEntry {
    /// Computed whole, holding at most `height` lookups open.
    Whole { verdict: NameVerdict, height: usize },
    /// Cut when asked at `depth` open lookups, so also at any more. A cycle is
    /// cut wherever it is entered, which is `depth` 0.
    Cut { depth: usize },
}

impl MemoEntry {
    fn verdict(&self) -> NameVerdict {
        match self {
            Self::Whole { verdict, .. } => verdict.clone(),
            Self::Cut { .. } => NameVerdict::MaybeExternal,
        }
    }

    /// The verdict computing the name here would give, with the same effect on
    /// the lookup asking; `None` when only computing it can tell.
    fn answer_here(self) -> Option<NameVerdict> {
        OPEN_LOOKUPS.with_borrow_mut(|open| match &self {
            Self::Whole { height, .. } if open.depth + height <= NAME_DEPTH_MAX => {
                open.peak = open.peak.max(open.depth + height);
                Some(self.verdict())
            }
            Self::Whole { .. } => {
                open.cut = open.cut.max(Some(Cut::Depth));
                Some(NameVerdict::MaybeExternal)
            }
            Self::Cut { depth } if open.depth >= *depth => {
                let cut = if *depth == 0 { Cut::Cycle } else { Cut::Depth };
                open.cut = open.cut.max(Some(cut));
                Some(NameVerdict::MaybeExternal)
            }
            Self::Cut { .. } => None,
        })
    }
}

/// Why a lookup was cut. Ordered: a cycle outranks a depth, because it cuts
/// the lookup wherever it is asked from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Cut {
    Depth,
    Cycle,
}

/// The lookups open on this call stack. Thread-local for the reason
/// [`super::inference`] gives.
#[derive(Default)]
struct OpenLookups {
    /// The open member lookups, by hash of what they ask.
    members: Vec<u64>,
    /// Member lookups and supertype walks open now.
    depth: usize,
    /// The deepest `depth` the current [`Lookup`] reached.
    peak: usize,
    /// Whether the current [`Lookup`] was cut.
    cut: Option<Cut>,
}

thread_local! {
    static OPEN_LOOKUPS: std::cell::RefCell<OpenLookups> =
        std::cell::RefCell::new(OpenLookups::default());
}

/// One member lookup or supertype walk, open while it lives.
#[must_use = "the lookup is open only while the frame lives"]
struct MemberFrame {
    member: bool,
}

impl MemberFrame {
    /// Open the member lookup `question`, or `None` (and mark the lookup cut)
    /// when it is already open or there is no depth left.
    fn open(question: impl std::hash::Hash) -> Option<Self> {
        use std::hash::Hasher;
        let mut hasher = std::hash::DefaultHasher::new();
        question.hash(&mut hasher);
        let key = hasher.finish();
        OPEN_LOOKUPS.with_borrow_mut(|open| {
            if open.members.contains(&key) {
                open.cut = Some(Cut::Cycle);
                return None;
            }
            open.descend()?;
            open.members.push(key);
            Some(Self { member: true })
        })
    }

    /// Go one supertype deeper, or `None` when there is no depth left.
    fn descend() -> Option<Self> {
        OPEN_LOOKUPS.with_borrow_mut(|open| {
            open.descend()?;
            Some(Self { member: false })
        })
    }
}

impl OpenLookups {
    fn descend(&mut self) -> Option<()> {
        if self.depth >= NAME_DEPTH_MAX {
            self.cut = self.cut.max(Some(Cut::Depth));
            return None;
        }
        self.depth += 1;
        self.peak = self.peak.max(self.depth);
        Some(())
    }
}

impl Drop for MemberFrame {
    fn drop(&mut self) {
        OPEN_LOOKUPS.with_borrow_mut(|open| {
            open.depth -= 1;
            if self.member {
                open.members.pop();
            }
        });
    }
}

/// Measures one memoised lookup: how deep it went, and whether it was cut.
struct Lookup {
    depth: usize,
    outer_peak: usize,
    outer_cut: Option<Cut>,
}

impl Lookup {
    fn begin() -> Self {
        OPEN_LOOKUPS.with_borrow_mut(|open| {
            let outer = Self {
                depth: open.depth,
                outer_peak: open.peak,
                outer_cut: open.cut.take(),
            };
            open.peak = open.depth;
            outer
        })
    }

    /// The memo entry for `verdict`. A cut lookup abstains whatever it found,
    /// and so does the lookup that asked for it: the two are then the same
    /// whether this one was computed or read back.
    fn finish(self, verdict: NameVerdict) -> MemoEntry {
        OPEN_LOOKUPS.with_borrow_mut(|open| {
            let height = open.peak - self.depth;
            let cut = open.cut;
            open.peak = open.peak.max(self.outer_peak);
            open.cut = cut.max(self.outer_cut);
            match cut {
                None => MemoEntry::Whole { verdict, height },
                Some(Cut::Depth) => MemoEntry::Cut { depth: self.depth },
                Some(Cut::Cycle) => MemoEntry::Cut { depth: 0 },
            }
        })
    }
}

fn kind_in(kind: SymbolKind, namespace: Namespace) -> bool {
    match namespace {
        Namespace::Type => is_type_kind(kind),
        Namespace::Value => true,
        Namespace::Method => is_callable(kind),
    }
}

fn is_callable(kind: SymbolKind) -> bool {
    matches!(kind, SymbolKind::Function | SymbolKind::Method)
}

/// A tie of two or more declarations; anything less is not a tie, and the
/// honest verdict is that something unseen may also name it.
fn ambiguous(mut ids: Vec<DeclId>) -> NameVerdict {
    ids.sort();
    ids.dedup();
    if ids.len() >= 2 {
        NameVerdict::Ambiguous(ids)
    } else {
        NameVerdict::MaybeExternal
    }
}

/// How deep the supertypes of one type are followed.
const INHERITANCE_DEPTH_MAX: usize = 64;

/// What an inherited-member walk found.
enum Inherited {
    Hit(NameVerdict),
    /// A supertype outside the index (or one too deep to follow, or inheriting
    /// from itself) could declare the name.
    MaybeSupplied,
    Nothing,
}

/// What the local scope says about a name.
enum Local {
    /// A function or class declared in the enclosing callable, by offset.
    Declared,
    /// A variable or parameter binding of the enclosing callable.
    Variable,
    Nothing,
}

impl Resolver {
    /// Resolve the name `name` written at `site`. A dotted `name` is a
    /// qualified spelling (rank 1).
    pub fn resolve_name(
        &self,
        site: &NameSite<'_>,
        name: &str,
        namespace: Namespace,
    ) -> NameVerdict {
        if !matches!(site.language, "kotlin" | "java") {
            return NameVerdict::Unmodelled;
        }
        deps::record_bucket(deps::whole_bucket_id(deps::TableId::JvmTables));
        let package = match self
            .jvm_package_by_file
            .get(site.file)
            .and_then(|raw| Package::new(raw))
        {
            Some(package) => package,
            None if site.language == "java" && self.jvm_decl_index.contains_key(site.file) => {
                Package::unnamed()
            }
            None => return NameVerdict::Unmodelled,
        };
        let package = package.as_str();
        let scope = self.scope_at(site.file, site.byte_offset);
        let local = self.local_state(site, name, namespace);
        if name.contains('.') {
            let head = name.split('.').next().unwrap_or(name);
            if site.language == "java"
                && namespace == Namespace::Type
                && self.java_in_scope_type_parameter(site.file, site.byte_offset, head)
            {
                return NameVerdict::Local;
            }
            if !matches!(
                self.local_state(site, head, Namespace::Value),
                Local::Nothing
            ) {
                return NameVerdict::Local;
            }
            return self.resolve_chain_qualified(
                site.file,
                site.language,
                package,
                scope,
                name,
                namespace,
            );
        }
        // A Java type parameter in scope (enclosing class/interface/record/method/
        // constructor) shadows enclosing types, explicit single-type imports,
        // same-package types, star imports, and `java.lang` (JLS 6.4.1).
        if site.language == "java"
            && namespace == Namespace::Type
            && self.java_in_scope_type_parameter(site.file, site.byte_offset, name)
        {
            return NameVerdict::Local;
        }
        if matches!(local, Local::Declared) {
            return NameVerdict::Local;
        }
        let verdict = self.resolve_lexical(
            site.file,
            site.language,
            package,
            scope,
            name,
            namespace,
            true,
            true,
        );
        if namespace != Namespace::Type && self.inside_local_class(site.file, site.byte_offset) {
            return NameVerdict::MaybeExternal;
        }
        if matches!(local, Local::Variable) {
            match verdict {
                NameVerdict::Unbound => NameVerdict::Local,
                _ => NameVerdict::MaybeExternal,
            }
        } else {
            verdict
        }
    }

    /// Resolve a bare Kotlin `ReferenceKind::Name` to a top-level declaration
    /// in the same package via `Resolution::SamePackage`.
    ///
    /// In-repo enclosing/inherited members and local declarations/bindings
    /// shadow the package target. Type-kind targets (`object`, `class`, `enum`,
    /// `interface`) remain resolvable inside subclasses of external supertypes
    /// (matching `inherited_member` for `Namespace::Type`), whereas non-type
    /// targets (`val`, `var`, `const val`, `fun`) abstain conservatively when
    /// an enclosing class has an unresolved external supertype.
    pub(super) fn kotlin_same_package_name_resolution(
        &self,
        ext: &Extraction,
        reference: &ExtractedReference,
    ) -> Option<Resolution> {
        deps::record_bucket(deps::whole_bucket_id(deps::TableId::JvmTables));
        let file = ext.file_path.as_str();
        let name = reference.name.as_str();
        if name.contains('.') {
            return None;
        }
        let package = self
            .jvm_package_by_file
            .get(file)
            .and_then(|raw| Package::new(raw))?;
        let site = NameSite {
            file,
            language: "kotlin",
            enclosing: reference.enclosing_symbol.as_deref(),
            byte_offset: reference.span.start_byte,
            call: false,
        };
        if !matches!(
            self.local_state(&site, name, Namespace::Value),
            Local::Nothing
        ) {
            return None;
        }
        if self
            .explicit_import_rank(file, name, Namespace::Value)
            .is_some()
        {
            return None;
        }
        let NameVerdict::Decl(id) =
            self.same_package_rank(file, package.as_str(), name, Namespace::Value)?
        else {
            return None;
        };
        if id.file.as_ref() == file {
            return None;
        }
        let row = self.jvm_decl(&id)?;
        let target_is_type = is_type_kind(row.kind);
        if !target_is_type && self.inside_local_class(file, site.byte_offset) {
            return None;
        }
        if let Some(scope) = self.scope_at(file, site.byte_offset) {
            for owner in self.type_chain(scope) {
                if let Some(verdict) = self.member_rank(file, owner, name, Namespace::Value) {
                    match verdict {
                        NameVerdict::MaybeExternal if target_is_type => {
                            if self
                                .member_rank(file, owner, name, Namespace::Type)
                                .is_some()
                            {
                                return None;
                            }
                        }
                        _ => return None,
                    }
                }
            }
        }
        Some(Resolution::SamePackage {
            target_symbol: row.symbol.clone(),
            target_file: id.file.to_string(),
            package_name: row.package.as_str().to_string(),
        })
    }

    /// Resolve a bare Java head segment in `Namespace::Type` without
    /// unindexed-star fallback, to determine whether a `TypeQualifier` head is
    /// claimed as a `TypeName` (explicit import, enclosing/same-package type,
    /// `java.lang`, or local/type-parameter) rather than a package prefix
    /// (JLS 6.5; §10.2 rule 2, BLOCK #3).
    pub(super) fn java_head_is_type_name(&self, site: &NameSite<'_>, head: &str) -> bool {
        if self.java_in_scope_type_parameter(site.file, site.byte_offset, head) {
            return true;
        }
        if matches!(
            self.local_state(site, head, Namespace::Type),
            Local::Declared
        ) {
            return true;
        }
        let package = match self
            .jvm_package_by_file
            .get(site.file)
            .and_then(|raw| Package::new(raw))
        {
            Some(package) => package,
            None if self.jvm_decl_index.contains_key(site.file) => Package::unnamed(),
            None => return false,
        };
        let scope = self.scope_at(site.file, site.byte_offset);
        if !matches!(
            self.resolve_lexical(
                site.file,
                "java",
                package.as_str(),
                scope,
                head,
                Namespace::Type,
                false,
                false,
            ),
            NameVerdict::Unbound | NameVerdict::Unmodelled
        ) {
            return true;
        }
        // Under an unindexed star import (`import java.util.*;`, `import ext.*;`,
        // `import static ext.Holder.*;`), a capitalized qualifier head (`Map` in
        // `Map.Entry`, `Outer` in `Outer.Inner`) may be a class imported on
        // demand rather than a package prefix; keep its ledger row rather than
        // dropping it silently (J-P04b / BLOCK-2).
        head.chars()
            .next()
            .is_some_and(|ch| ch.is_ascii_uppercase())
            && self.jvm_imports.get(site.file).is_some_and(|imports| {
                imports.stars.iter().any(|star| {
                    !self.jvm_known_packages.contains(&star.source)
                        && !self.jvm_decl_by_fqn.contains_key(star.source.as_str())
                })
            })
    }

    // ------------------------------------------------------------ rank 2

    /// Whether `offset` is inside the body of a class declared inside a callable.
    fn inside_local_class(&self, file: &str, offset: usize) -> bool {
        self.jvm_local_decls.get(file).is_some_and(|locals| {
            locals.iter().any(|local| {
                local
                    .body
                    .is_some_and(|(start, end)| start <= offset && offset < end)
            })
        })
    }

    fn local_state(&self, site: &NameSite<'_>, name: &str, namespace: Namespace) -> Local {
        if namespace == Namespace::Method {
            return Local::Nothing;
        }
        let declared = self.jvm_local_decls.get(site.file).is_some_and(|locals| {
            locals.iter().any(|local| {
                local.name == name
                    && (namespace == Namespace::Value || local.is_type)
                    && local.visible.0 <= site.byte_offset
                    && site.byte_offset < local.visible.1
            })
        });
        if declared {
            return Local::Declared;
        }
        if namespace == Namespace::Type || (site.call && site.language == "java") {
            return Local::Nothing;
        }
        let mut scope = site.enclosing.map(str::to_string);
        for _ in 0..Self::HERITAGE_WALK_MAX_DEPTH {
            let Some(current) = scope else {
                return Local::Nothing;
            };
            if self.scope_locals.contains(&(
                site.file.to_string(),
                current.clone(),
                name.to_string(),
            )) {
                return Local::Variable;
            }
            scope = self
                .symbol_parents
                .get(&(site.file.to_string(), current))
                .cloned();
        }
        Local::Nothing
    }

    // ------------------------------------------------- lexical scope (3-8)

    #[allow(clippy::too_many_arguments)]
    fn resolve_lexical(
        &self,
        file: &str,
        language: &str,
        package: &str,
        scope: Option<usize>,
        name: &str,
        namespace: Namespace,
        star_fallback: bool,
        check_ext_super_types: bool,
    ) -> NameVerdict {
        let key = MemoKey {
            file: file.to_string(),
            scope,
            name: name.to_string(),
            namespace,
            star_fallback,
            check_ext_super_types,
        };
        let known = self
            .name_memo
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&key)
            .cloned();
        if let Some(verdict) = known.and_then(MemoEntry::answer_here) {
            return verdict;
        }
        let lookup = Lookup::begin();
        let verdict = self.resolve_ranks(
            file,
            language,
            package,
            scope,
            name,
            namespace,
            star_fallback,
            check_ext_super_types,
        );
        let entry = lookup.finish(verdict);
        let verdict = entry.verdict();
        self.name_memo
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(key, entry);
        verdict
    }

    #[allow(clippy::too_many_arguments)]
    fn resolve_ranks(
        &self,
        file: &str,
        language: &str,
        package: &str,
        scope: Option<usize>,
        name: &str,
        namespace: Namespace,
        star_fallback: bool,
        check_ext_super_types: bool,
    ) -> NameVerdict {
        // 3. enclosing types, innermost to outermost.
        if let Some(row) = scope {
            for (depth, owner) in self.type_chain(row).into_iter().enumerate() {
                if let Some(verdict) = self.member_rank(file, owner, name, namespace) {
                    if depth > 0
                        && language != "java"
                        && !self.is_type_verdict(&verdict)
                        && verdict != NameVerdict::MaybeExternal
                    {
                        return NameVerdict::MaybeExternal;
                    }
                    return verdict;
                }
                // JLS 6.5.5.1: an enclosing type declaration is in scope inside
                // its own body and all nested/anonymous types within it, and is
                // never shadowed by an external supertype of itself.
                if language == "java" && namespace == Namespace::Type {
                    let decl = &self.jvm_decl_rows[owner];
                    let simple = decl
                        .id
                        .path
                        .rsplit('.')
                        .next()
                        .unwrap_or(decl.id.path.as_ref());
                    if is_type_kind(decl.kind) && simple == name && !simple.starts_with('<') {
                        return NameVerdict::Decl(decl.id.clone());
                    }
                }
            }
        }
        // 4. explicit imports.
        if let Some(verdict) = self.explicit_import_rank(file, name, namespace) {
            return verdict;
        }
        // 5. the same package. A method has no package-level route.
        //    In Java, a member type inherited from an external supertype (e.g.
        //    `Thread.State` in `class Worker extends Thread`) outranks a
        //    same-package type (`q.State`) per JLS 6.5.5.2 (§10.2 rule 5, FIX #1).
        if namespace != Namespace::Method {
            if let Some(verdict) = self.same_package_rank(file, package, name, namespace) {
                if check_ext_super_types
                    && language == "java"
                    && namespace == Namespace::Type
                    && scope
                        .is_some_and(|row| self.type_chain_has_unresolved_supertype_for_types(row))
                {
                    return NameVerdict::MaybeExternal;
                }
                return verdict;
            }
        }
        // 6. star imports, and a star of a library package that could supply it.
        let star = if namespace == Namespace::Method {
            self.static_star_rank(file, name)
        } else {
            self.star_import_rank(file, name, namespace, star_fallback)
        };
        if let Some(verdict) = star {
            if check_ext_super_types
                && language == "java"
                && namespace == Namespace::Type
                && matches!(
                    verdict,
                    NameVerdict::Decl(_) | NameVerdict::Overloads(_) | NameVerdict::Ambiguous(_)
                )
                && scope.is_some_and(|row| self.type_chain_has_unresolved_supertype_for_types(row))
            {
                return NameVerdict::MaybeExternal;
            }
            return verdict;
        }
        // 7. default imports. A method is never default-imported.
        if namespace != Namespace::Method {
            if let Some(fqn) =
                crate::builtins::default_import(language, name, namespace == Namespace::Type)
            {
                return NameVerdict::External(fqn);
            }
        }
        // 8.
        NameVerdict::Unbound
    }

    fn is_type_verdict(&self, verdict: &NameVerdict) -> bool {
        let kind_of = |id: &DeclId| {
            self.jvm_row_of(id)
                .map(|row| self.jvm_decl_rows[row].kind)
                .is_some_and(is_type_kind)
        };
        match verdict {
            NameVerdict::Decl(id) => kind_of(id),
            NameVerdict::Overloads(ids) | NameVerdict::Ambiguous(ids) => ids.iter().all(kind_of),
            _ => true,
        }
    }

    /// The type rows enclosing `row`, itself first, outermost last.
    fn type_chain(&self, row: usize) -> Vec<usize> {
        let mut chain = vec![row];
        let decl = &self.jvm_decl_rows[row];
        if let Some(types) = self.jvm_file_types.get(&decl.id.file) {
            let mut outer: Vec<usize> = types
                .iter()
                .copied()
                .filter(|&other| other != row && self.type_contains(other, row))
                .collect();
            outer.sort_by_key(|&other| {
                let span = self.jvm_decl_rows[other].span;
                span.1 - span.0
            });
            chain.extend(outer);
        }
        chain
    }

    /// Whether type row `outer` strictly contains row `inner`.
    fn type_contains(&self, outer: usize, inner: usize) -> bool {
        let (o, i) = (
            self.jvm_decl_rows[outer].span,
            self.jvm_decl_rows[inner].span,
        );
        o.0 <= i.0 && i.1 <= o.1 && o != i
    }

    /// The lexical scope a name written at `offset` is resolved in: the
    /// innermost type whose *body* holds it.
    fn scope_at(&self, file: &str, offset: usize) -> Option<usize> {
        let mut scope = self.innermost_type_at(file, offset);
        while let Some(row) = scope {
            let decl = &self.jvm_decl_rows[row];
            if decl.header_end > 0 && decl.span.0 <= offset && offset < decl.header_end {
                scope = self.parent_type(row);
            } else {
                break;
            }
        }
        scope
    }

    /// The smallest type of `file` whose span holds `offset`.
    fn innermost_type_at(&self, file: &str, offset: usize) -> Option<usize> {
        self.jvm_file_types
            .get(file)?
            .iter()
            .copied()
            .filter(|&row| {
                let span = self.jvm_decl_rows[row].span;
                span.0 <= offset && offset < span.1
            })
            .min_by_key(|&row| {
                let span = self.jvm_decl_rows[row].span;
                span.1 - span.0
            })
    }

    /// The smallest type strictly containing type row `row`.
    fn parent_type(&self, row: usize) -> Option<usize> {
        let types = self.jvm_file_types.get(&self.jvm_decl_rows[row].id.file)?;
        types
            .iter()
            .copied()
            .filter(|&other| other != row && self.type_contains(other, row))
            .min_by_key(|&other| {
                let span = self.jvm_decl_rows[other].span;
                span.1 - span.0
            })
    }

    // ------------------------------------------------------------ rank 3

    fn own_members(
        &self,
        file: &str,
        owner: usize,
        name: &str,
        namespace: Namespace,
    ) -> Vec<&JvmDecl> {
        self.jvm_members
            .get(&(owner, name.to_string()))
            .map(|rows| {
                rows.iter()
                    .map(|row| &self.jvm_decl_rows[row])
                    .filter(|row| kind_in(row.kind, namespace) && visible_from(row, file))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// `name` among the members of type row `owner`: its own, then inherited.
    fn member_rank(
        &self,
        file: &str,
        owner: usize,
        name: &str,
        namespace: Namespace,
    ) -> Option<NameVerdict> {
        let own = self.own_members(file, owner, name, namespace);
        if let Some(verdict) = self.verdict_from_rows(file, &own, namespace) {
            return Some(verdict);
        }
        // `class A extends B.C` beside `class B extends A.C`: finding `C` in one
        // asks the other for it. `visited` belongs to one walk and cannot see it.
        let Some(_frame) = MemberFrame::open((file, owner, name, namespace)) else {
            return Some(NameVerdict::MaybeExternal);
        };
        let mut visited: HashSet<usize> = HashSet::from([owner]);
        match self.inherited_member(file, owner, name, namespace, 0, &mut visited) {
            Inherited::Hit(verdict) => Some(verdict),
            Inherited::MaybeSupplied => Some(NameVerdict::MaybeExternal),
            Inherited::Nothing => None,
        }
    }

    /// Members `name` of the supertypes of type row `owner`.
    fn inherited_member(
        &self,
        file: &str,
        owner: usize,
        name: &str,
        namespace: Namespace,
        depth: usize,
        visited: &mut HashSet<usize>,
    ) -> Inherited {
        let Some(heritage) = self.jvm_heritage.get(&owner) else {
            return Inherited::Nothing;
        };
        if depth >= INHERITANCE_DEPTH_MAX {
            return Inherited::MaybeSupplied;
        }
        let Some(_frame) = MemberFrame::descend() else {
            return Inherited::MaybeSupplied;
        };
        let decl = &self.jvm_decl_rows[owner];
        let declaring_scope = self.parent_type(owner);
        let language = if decl.id.file.ends_with(".java") {
            "java"
        } else {
            "kotlin"
        };
        let jvm_method = matches!(language, "java" | "kotlin") && namespace == Namespace::Method;
        let mut hits: Vec<(NameVerdict, SymbolKind)> = Vec::new();
        let mut unresolved = false;
        for (spelling, _offset) in heritage {
            if spelling == devmap_extract::model::OPAQUE_BASE {
                unresolved = true;
                continue;
            }
            let supertype = if spelling.contains('.') {
                self.resolve_chain_qualified(
                    &decl.id.file,
                    language,
                    decl.package.as_str(),
                    declaring_scope,
                    spelling,
                    Namespace::Type,
                )
            } else {
                self.resolve_lexical(
                    &decl.id.file,
                    language,
                    decl.package.as_str(),
                    declaring_scope,
                    spelling,
                    Namespace::Type,
                    false,
                    false,
                )
            };
            let NameVerdict::Decl(id) = supertype else {
                unresolved = true;
                continue;
            };
            let Some(super_row) = self.jvm_row_of(&id) else {
                unresolved = true;
                continue;
            };
            if !visited.insert(super_row) {
                continue;
            }
            let super_kind = self.jvm_decl_rows[super_row].kind;
            let own: Vec<&JvmDecl> = self
                .own_members(file, super_row, name, namespace)
                .into_iter()
                // A `private` member of a Java superclass (JLS 8.2; b9e26ee7
                // J7/Q22) and a `static` method declared on a Java interface
                // (JLS 8.4.8.2; J-P02 / J-P02b) are never inherited.
                .filter(|row| {
                    !jvm_method
                        || (!row.private_member
                            && !(super_kind == SymbolKind::Interface
                                && row.interface_static_method))
                })
                .collect();
            let found_here = self.verdict_from_rows(file, &own, namespace);
            if let Some(verdict) = found_here {
                hits.push((verdict, super_kind));
                // For JVM methods keep walking so multi-level overloads (`Mid` +
                // `Base`, b9e26ee7 Q1/Q2) are detected rather than picking one
                // without arity.
                if !jvm_method {
                    continue;
                }
            }
            match self.inherited_member(file, super_row, name, namespace, depth + 1, visited) {
                Inherited::Hit(verdict) => {
                    let kind = self.declaring_type_kind_of(&verdict).unwrap_or(super_kind);
                    hits.push((verdict, kind));
                }
                Inherited::MaybeSupplied => unresolved = true,
                Inherited::Nothing => {}
            }
        }
        if unresolved && namespace != Namespace::Type {
            // Adopt `b9e26ee7` (`jvm_bare_member_is_provable`) for Java bare
            // inherited method calls (§10.3 Q1): a single non-overloaded method
            // declared on an in-repo **class** (not an interface, whose default
            // an external superclass could shadow: Q23/Q24) stays provable even
            // when another supertype/interface is external (e.g. `implements
            // Runnable` / `Iterable`, or `Base extends Service`).
            if jvm_method && hits.len() == 1 {
                if let (NameVerdict::Decl(ref id), owner_kind) = hits[0] {
                    if owner_kind != SymbolKind::Interface {
                        return Inherited::Hit(NameVerdict::Decl(id.clone()));
                    }
                }
            }
            return Inherited::MaybeSupplied;
        }
        match hits.len() {
            0 => Inherited::Nothing,
            1 => Inherited::Hit(hits.remove(0).0),
            _ => {
                let mut ids: Vec<DeclId> = Vec::new();
                for (hit, _) in hits {
                    match hit {
                        NameVerdict::Decl(id) => ids.push(id),
                        NameVerdict::Overloads(more) | NameVerdict::Ambiguous(more) => {
                            ids.extend(more)
                        }
                        _ => {}
                    }
                }
                ids.sort();
                ids.dedup();
                if ids.len() == 1 {
                    Inherited::Hit(NameVerdict::Decl(ids.remove(0)))
                } else {
                    Inherited::Hit(ambiguous(ids))
                }
            }
        }
    }

    /// The `SymbolKind` of the type that owns the declaration named by
    /// `verdict`, when `verdict` is a single `Decl`.
    fn declaring_type_kind_of(&self, verdict: &NameVerdict) -> Option<SymbolKind> {
        let NameVerdict::Decl(id) = verdict else {
            return None;
        };
        let row = self.jvm_row_of(id)?;
        let decl = &self.jvm_decl_rows[row];
        if decl.container.is_empty() {
            return None;
        }
        let owner_id = DeclId {
            file: decl.id.file.clone(),
            path: decl.container.clone(),
        };
        let owner_row = self.jvm_row_of(&owner_id)?;
        Some(self.jvm_decl_rows[owner_row].kind)
    }

    /// Package-aware Java `super.m()`, `super::m`, and qualified
    /// `Interface.super.m()` / `Outer.super.m()` dispatch over `jvm_heritage`.
    ///
    /// Excludes `private` methods and `interface static` methods recorded in
    /// `JavaFacts`, and fails closed (`None`) whenever an external/opaque
    /// supertype may supply the method, when multiple declarations tie, or when
    /// `jvm_heritage` rows are absent (e.g. pre-`JavaFacts` cached payloads).
    pub(super) fn java_super_method_target(
        &self,
        site: &NameSite<'_>,
        method: &str,
        qualifier: Option<&str>,
    ) -> Option<DeclId> {
        deps::record_bucket(deps::whole_bucket_id(deps::TableId::JvmTables));
        let owner = self.scope_at(site.file, site.byte_offset)?;
        if let Some(qual) = qualifier {
            let NameVerdict::Decl(qual_id) = self.resolve_name(site, qual, Namespace::Type) else {
                return None;
            };
            let qual_row = self.jvm_row_of(&qual_id)?;
            let qual_kind = self.jvm_decl_rows[qual_row].kind;
            if qual_kind == SymbolKind::Interface {
                let in_heritage = self
                    .type_chain(owner)
                    .into_iter()
                    .any(|ty| self.java_type_has_direct_heritage(ty, qual_row));
                if !in_heritage {
                    return None;
                }
                return match self.java_super_own_method(site.file, qual_row, method) {
                    Some(NameVerdict::Decl(id)) => Some(id),
                    Some(_) => None,
                    None => self.java_super_walk(site.file, qual_row, method),
                };
            }
            if self.type_chain(owner).contains(&qual_row) {
                return self.java_super_walk(site.file, qual_row, method);
            }
            return None;
        }
        self.java_super_walk(site.file, owner, method)
    }

    /// Own non-private, non-interface-static methods named `method` declared on
    /// `super_row`.
    fn java_super_own_method(
        &self,
        file: &str,
        super_row: usize,
        method: &str,
    ) -> Option<NameVerdict> {
        let super_kind = self.jvm_decl_rows[super_row].kind;
        let own: Vec<&JvmDecl> = self
            .own_members(file, super_row, method, Namespace::Method)
            .into_iter()
            .filter(|row| {
                !row.private_member
                    && !(super_kind == SymbolKind::Interface && row.interface_static_method)
            })
            .collect();
        self.verdict_from_rows(file, &own, Namespace::Method)
    }

    /// Resolves one `jvm_heritage` spelling on `owner` in `owner`'s declaring
    /// file, package, and enclosing scope.
    fn java_resolve_heritage_row(&self, owner: usize, spelling: &str) -> Option<usize> {
        if spelling == devmap_extract::model::OPAQUE_BASE {
            return None;
        }
        let decl = &self.jvm_decl_rows[owner];
        let declaring_scope = self.parent_type(owner);
        let language = if decl.id.file.ends_with(".java") {
            "java"
        } else {
            "kotlin"
        };
        let verdict = if spelling.contains('.') {
            self.resolve_chain_qualified(
                &decl.id.file,
                language,
                decl.package.as_str(),
                declaring_scope,
                spelling,
                Namespace::Type,
            )
        } else {
            self.resolve_lexical(
                &decl.id.file,
                language,
                decl.package.as_str(),
                declaring_scope,
                spelling,
                Namespace::Type,
                false,
                false,
            )
        };
        match verdict {
            NameVerdict::Decl(id) => self.jvm_row_of(&id),
            _ => None,
        }
    }

    /// Whether `target_row` is a direct `jvm_heritage` supertype of `owner`.
    fn java_type_has_direct_heritage(&self, owner: usize, target_row: usize) -> bool {
        let Some(heritage) = self.jvm_heritage.get(&owner) else {
            return false;
        };
        heritage.iter().any(|(spelling, _)| {
            self.java_resolve_heritage_row(owner, spelling) == Some(target_row)
        })
    }

    /// Bounded BFS walk over `jvm_heritage` starting from `start_owner`'s
    /// direct supertypes (never inspecting `start_owner` itself).
    fn java_super_walk(&self, file: &str, start_owner: usize, method: &str) -> Option<DeclId> {
        self.jvm_heritage.get(&start_owner)?;
        let mut visited: HashSet<usize> = HashSet::from([start_owner]);
        let mut parents: Vec<usize> = vec![start_owner];
        let mut iface_hits: Vec<DeclId> = Vec::new();
        let mut unresolved = false;

        for _ in 0..INHERITANCE_DEPTH_MAX {
            if parents.is_empty() {
                break;
            }
            let mut class_hits: Vec<DeclId> = Vec::new();
            let mut next_parents: Vec<usize> = Vec::new();

            for parent in parents {
                let Some(heritage) = self.jvm_heritage.get(&parent) else {
                    continue;
                };
                for (spelling, _offset) in heritage {
                    let Some(super_row) = self.java_resolve_heritage_row(parent, spelling) else {
                        unresolved = true;
                        continue;
                    };
                    if !visited.insert(super_row) {
                        continue;
                    }
                    let super_kind = self.jvm_decl_rows[super_row].kind;
                    match self.java_super_own_method(file, super_row, method) {
                        Some(NameVerdict::Decl(id)) => {
                            if super_kind == SymbolKind::Interface {
                                iface_hits.push(id);
                            } else {
                                class_hits.push(id);
                            }
                        }
                        Some(_) => return None,
                        None => next_parents.push(super_row),
                    }
                }
            }

            class_hits.sort();
            class_hits.dedup();
            if class_hits.len() == 1 {
                return class_hits.into_iter().next();
            }
            if class_hits.len() > 1 {
                return None;
            }
            parents = next_parents;
        }

        if unresolved {
            return None;
        }
        iface_hits.sort();
        iface_hits.dedup();
        (iface_hits.len() == 1)
            .then(|| iface_hits.into_iter().next())
            .flatten()
    }

    // ------------------------------------------------------------ rank 4

    fn explicit_import_rank(
        &self,
        file: &str,
        name: &str,
        namespace: Namespace,
    ) -> Option<NameVerdict> {
        let imports = self.jvm_imports.get(file)?;
        let mut paths: Vec<&str> = imports
            .explicit
            .iter()
            .filter(|import| namespace != Namespace::Method || import.is_static)
            .filter(|import| import.local() == name)
            .map(|import| import.path.as_str())
            .collect();
        paths.sort_unstable();
        paths.dedup();
        match paths.as_slice() {
            [] => None,
            [path] => self.import_path_verdict(file, path, namespace),
            several => {
                let mut ids: Vec<DeclId> = Vec::new();
                for path in several {
                    match self.import_path_verdict(file, path, namespace) {
                        Some(NameVerdict::Decl(id)) => ids.push(id),
                        Some(NameVerdict::Overloads(more) | NameVerdict::Ambiguous(more)) => {
                            ids.extend(more)
                        }
                        _ => {}
                    }
                }
                Some(ambiguous(ids))
            }
        }
    }

    fn import_path_verdict(
        &self,
        file: &str,
        path: &str,
        namespace: Namespace,
    ) -> Option<NameVerdict> {
        let all = self.jvm_decls(path);
        if !all.is_empty() {
            let named: Vec<&JvmDecl> = all
                .into_iter()
                .filter(|row| kind_in(row.kind, namespace))
                .collect();
            let rows: Vec<&JvmDecl> = named
                .iter()
                .copied()
                .filter(|row| visible_from(row, file))
                .collect();
            if rows.is_empty() && !named.is_empty() {
                return Some(NameVerdict::MaybeExternal);
            }
            return self.verdict_from_rows(file, &rows, namespace);
        }
        let segments: Vec<&str> = path.split('.').collect();
        for split in (1..segments.len()).rev() {
            let prefix = segments[..split].join(".");
            let owners: Vec<DeclId> = self
                .jvm_decls(&prefix)
                .into_iter()
                .filter(|row| is_type_kind(row.kind))
                .map(|row| row.id.clone())
                .collect();
            let [owner] = owners.as_slice() else {
                continue;
            };
            let mut rest: Vec<&str> = segments[split..].to_vec();
            if rest.len() > 1 && rest[0] == "Companion" {
                rest.remove(0);
            }
            return Some(
                match self.walk_members(file, owner.clone(), &rest, namespace) {
                    NameVerdict::Unbound => NameVerdict::MaybeExternal,
                    found => found,
                },
            );
        }
        let in_repo = (1..segments.len()).any(|split| {
            let prefix = segments[..split].join(".");
            self.jvm_known_packages.contains(&prefix)
                || self.jvm_decl_by_fqn.contains_key(prefix.as_str())
        });
        Some(if in_repo {
            NameVerdict::MaybeExternal
        } else {
            NameVerdict::External(path.to_string())
        })
    }

    /// Whether any type on the lexical chain starting at `row` has an
    /// unresolved/external supertype anywhere in its heritage graph.
    ///
    /// When `ignore_memberless_jdk` is `true` (used for `Namespace::Type`
    /// nested-type shadowing checks), known JDK interfaces/types that declare
    /// zero nested member types (`Serializable`, `Comparable`, `Closeable`,
    /// `CharSequence`, `Supplier`, `Object`, etc.) do not trigger abstention.
    fn type_chain_has_unresolved_supertype_inner(
        &self,
        row: usize,
        ignore_memberless_jdk: bool,
    ) -> bool {
        let mut seen: HashSet<usize> = HashSet::new();
        let mut pending = self.type_chain(row);
        while let Some(owner) = pending.pop() {
            if !seen.insert(owner) {
                continue;
            }
            let Some(heritage) = self.jvm_heritage.get(&owner) else {
                continue;
            };
            let decl = &self.jvm_decl_rows[owner];
            let declaring_scope = self.parent_type(owner);
            for (spelling, _offset) in heritage {
                if spelling == devmap_extract::model::OPAQUE_BASE {
                    return true;
                }
                let verdict = if spelling.contains('.') {
                    self.resolve_chain_qualified(
                        &decl.id.file,
                        "java",
                        decl.package.as_str(),
                        declaring_scope,
                        spelling,
                        Namespace::Type,
                    )
                } else {
                    self.resolve_lexical(
                        &decl.id.file,
                        "java",
                        decl.package.as_str(),
                        declaring_scope,
                        spelling,
                        Namespace::Type,
                        false,
                        false,
                    )
                };
                match verdict {
                    NameVerdict::Decl(id) => match self.jvm_row_of(&id) {
                        Some(super_row) => pending.push(super_row),
                        None => return true,
                    },
                    NameVerdict::External(fqn)
                        if ignore_memberless_jdk
                            && crate::builtins::is_java_memberless_jdk_fqn(&fqn) =>
                    {
                        continue;
                    }
                    NameVerdict::Unbound
                        if ignore_memberless_jdk
                            && !spelling.contains('.')
                            && self.java_star_imports_prove_memberless_jdk(
                                &decl.id.file,
                                spelling,
                            ) =>
                    {
                        continue;
                    }
                    _ => return true,
                }
            }
        }
        false
    }

    /// Whether a bare supertype spelling unresolved by explicit/same-package/
    /// `java.lang` lookup is proven to be a memberless JDK interface imported
    /// via `import java.*.*;` (e.g. `import java.io.*;` for `Serializable`),
    /// with no non-JDK unindexed star import that could supply a competing type.
    fn java_star_imports_prove_memberless_jdk(&self, file: &str, spelling: &str) -> bool {
        let Some(imports) = self.jvm_imports.get(file) else {
            return false;
        };
        let mut matched_jdk = false;
        for star in imports.stars.iter().filter(|star| !star.is_static) {
            if self.jvm_known_packages.contains(&star.source)
                || self.jvm_decl_by_fqn.contains_key(star.source.as_str())
            {
                continue;
            }
            if !star.source.starts_with("java.") {
                return false;
            }
            let fqn = format!("{}.{spelling}", star.source);
            if crate::builtins::is_java_memberless_jdk_fqn(&fqn) {
                matched_jdk = true;
            }
        }
        matched_jdk
    }

    fn type_chain_has_unresolved_supertype(&self, row: usize) -> bool {
        self.type_chain_has_unresolved_supertype_inner(row, false)
    }

    fn type_chain_has_unresolved_supertype_for_types(&self, row: usize) -> bool {
        self.type_chain_has_unresolved_supertype_inner(row, true)
    }

    /// Whether a type of the lexical chain at `site` names a supertype that does not
    /// resolve to a declaration the index holds.
    pub(super) fn java_chain_has_unresolved_supertype(&self, site: &NameSite<'_>) -> bool {
        let Some(row) = self.scope_at(site.file, site.byte_offset) else {
            return false;
        };
        self.type_chain_has_unresolved_supertype(row)
    }

    /// Whether a type of the lexical chain at `site` names an external supertype
    /// that could declare a nested member type (excluding known memberless JDK
    /// interfaces and `java.lang.Object`).
    pub(super) fn java_chain_has_unresolved_supertype_for_types(
        &self,
        site: &NameSite<'_>,
    ) -> bool {
        let Some(row) = self.scope_at(site.file, site.byte_offset) else {
            return false;
        };
        self.type_chain_has_unresolved_supertype_for_types(row)
    }

    /// The extractor's symbol of the class declared inside a callable that the bare
    /// type name `name` means at `site`, when the verdict was [`NameVerdict::Local`].
    pub(super) fn java_local_type(&self, site: &NameSite<'_>, name: &str) -> Option<&str> {
        self.jvm_local_decls
            .get(site.file)?
            .iter()
            .filter(|local| {
                local.name == name
                    && local.is_type
                    && local.visible.0 <= site.byte_offset
                    && site.byte_offset < local.visible.1
            })
            .max_by_key(|local| local.visible.0)
            .map(|local| local.symbol.as_str())
    }

    /// Which rank of [`Self::resolve_ranks`] supplied the Java declaration `target`
    /// for the unqualified `name` at `site`, for the evidence tier of the edge only.
    pub(super) fn java_route_of(
        &self,
        site: &NameSite<'_>,
        name: &str,
        namespace: Namespace,
        target: &JvmDecl,
    ) -> JavaRoute {
        let file = site.file;
        if let Some(scope) = self.scope_at(file, site.byte_offset) {
            if self
                .type_chain(scope)
                .into_iter()
                .any(|owner| self.member_rank(file, owner, name, namespace).is_some())
            {
                return JavaRoute::EnclosingChain;
            }
        }
        let method = namespace == Namespace::Method;
        let imports = self.jvm_imports.get(file);
        if let Some(import) = imports.and_then(|imports| {
            imports
                .explicit
                .iter()
                .find(|import| import.local() == name && (!method || import.is_static))
        }) {
            return JavaRoute::Import(import.path.clone());
        }
        if !method && target.top_level {
            let same_package = self
                .jvm_package_by_file
                .get(file)
                .and_then(|raw| Package::new(raw))
                .unwrap_or_else(Package::unnamed);
            if same_package == target.package {
                return JavaRoute::SamePackage;
            }
        }
        if let Some(imports) = imports {
            for star in imports
                .stars
                .iter()
                .filter(|star| !method || star.is_static)
            {
                let supplies = if method {
                    self.jvm_decls(&star.source)
                        .into_iter()
                        .filter(|row| is_type_kind(row.kind))
                        .filter_map(|row| self.jvm_row_of(&row.id))
                        .any(
                            |owner| match self.member_rank(file, owner, name, namespace) {
                                Some(NameVerdict::Decl(id)) => id == target.id,
                                Some(NameVerdict::Overloads(ids) | NameVerdict::Ambiguous(ids)) => {
                                    ids.contains(&target.id)
                                }
                                _ => false,
                            },
                        )
                } else {
                    self.jvm_decls(&format!("{}.{name}", star.source))
                        .iter()
                        .any(|row| row.id == target.id)
                };
                if supplies {
                    return JavaRoute::Import(format!("{}.*", star.source));
                }
            }
        }
        if method {
            JavaRoute::EnclosingChain
        } else {
            JavaRoute::SamePackage
        }
    }

    // ------------------------------------------------------------ rank 5

    fn same_package_rank(
        &self,
        file: &str,
        package: &str,
        name: &str,
        namespace: Namespace,
    ) -> Option<NameVerdict> {
        let rows: Vec<&JvmDecl> = self
            .jvm_decls(&format!("{package}.{name}"))
            .into_iter()
            .filter(|row| row.top_level && kind_in(row.kind, namespace) && visible_from(row, file))
            .collect();
        self.verdict_from_rows(file, &rows, namespace)
    }

    // ------------------------------------------------------------ rank 6

    fn star_import_rank(
        &self,
        file: &str,
        name: &str,
        namespace: Namespace,
        star_fallback: bool,
    ) -> Option<NameVerdict> {
        let imports = self.jvm_imports.get(file)?;
        if imports.stars.is_empty() {
            return None;
        }
        let hidden: Vec<&str> = imports
            .explicit
            .iter()
            .filter(|import| import.renames())
            .map(|import| import.path.as_str())
            .collect();
        let mut rows: Vec<&JvmDecl> = Vec::new();
        let mut unindexed = false;
        for star in &imports.stars {
            let source = star.source.as_str();
            let is_type_source = self.jvm_decl_by_fqn.contains_key(source);
            let is_package = self.jvm_known_packages.contains(source);
            if !is_type_source && !is_package {
                unindexed = true;
                continue;
            }
            let fqn = format!("{source}.{name}");
            if hidden.contains(&fqn.as_str()) {
                continue;
            }
            rows.extend(self.jvm_decls(&fqn).into_iter().filter(|row| {
                kind_in(row.kind, namespace)
                    && visible_from(row, file)
                    && if is_type_source && !is_package {
                        is_type_kind(row.kind) || star.is_static
                    } else {
                        row.top_level
                    }
            }));
        }
        match self.verdict_from_rows(file, &rows, namespace) {
            Some(_) if unindexed => Some(NameVerdict::MaybeExternal),
            Some(verdict) => Some(verdict),
            None if unindexed && star_fallback => Some(NameVerdict::MaybeExternal),
            None => None,
        }
    }

    fn static_star_rank(&self, file: &str, name: &str) -> Option<NameVerdict> {
        let imports = self.jvm_imports.get(file)?;
        let mut hits: Vec<NameVerdict> = Vec::new();
        let mut unindexed = false;
        for star in imports.stars.iter().filter(|star| star.is_static) {
            let owners: Vec<usize> = self
                .jvm_decls(&star.source)
                .into_iter()
                .filter(|row| is_type_kind(row.kind) && visible_from(row, file))
                .filter_map(|row| self.jvm_row_of(&row.id))
                .collect();
            if owners.is_empty() {
                unindexed = true;
                continue;
            }
            for owner in owners {
                if let Some(verdict) = self.member_rank(file, owner, name, Namespace::Method) {
                    hits.push(verdict);
                }
            }
        }
        if unindexed {
            return Some(NameVerdict::MaybeExternal);
        }
        let mut ids: Vec<DeclId> = Vec::new();
        for hit in hits {
            match hit {
                NameVerdict::Decl(id) => ids.push(id),
                NameVerdict::Overloads(more) | NameVerdict::Ambiguous(more) => ids.extend(more),
                other => return Some(other),
            }
        }
        ids.sort();
        ids.dedup();
        match ids.len() {
            0 => None,
            1 => Some(NameVerdict::Decl(ids.remove(0))),
            _ => Some(NameVerdict::Ambiguous(ids)),
        }
    }

    // --------------------------------------------------------- shared

    fn verdict_from_rows(
        &self,
        file: &str,
        rows: &[&JvmDecl],
        namespace: Namespace,
    ) -> Option<NameVerdict> {
        match rows {
            [] => None,
            [one] => Some(if is_callable(one.kind) && one.copies > 1 {
                NameVerdict::Overloads(vec![one.id.clone()])
            } else {
                NameVerdict::Decl(one.id.clone())
            }),
            many => {
                let mut ids: Vec<DeclId> = many.iter().map(|row| row.id.clone()).collect();
                ids.sort();
                ids.dedup();
                if ids.len() == 1 {
                    return Some(NameVerdict::Decl(ids.remove(0)));
                }
                let types = many.iter().filter(|row| is_type_kind(row.kind)).count();
                let callables = many.iter().filter(|row| is_callable(row.kind)).count();
                if types == 0 && callables == many.len() {
                    return Some(NameVerdict::Overloads(ids));
                }
                if namespace == Namespace::Value && types == 1 && types + callables == many.len() {
                    return Some(NameVerdict::Overloads(ids));
                }
                if let Some(module) = self.jvm_module_of(file) {
                    let same: Vec<&&JvmDecl> = many
                        .iter()
                        .filter(|row| {
                            self.jvm_module_of(&row.id.file).as_deref() == Some(module.as_str())
                        })
                        .collect();
                    if let [only] = same.as_slice() {
                        return Some(NameVerdict::Decl(only.id.clone()));
                    }
                }
                Some(NameVerdict::Ambiguous(ids))
            }
        }
    }

    pub(super) fn jvm_module_of(&self, file: &str) -> Option<String> {
        let mut best: Option<&str> = None;
        for dir in &self.gradle_module_dirs {
            let inside = file
                .strip_prefix(dir.as_str())
                .is_some_and(|rest| rest.starts_with('/'));
            if inside && best.is_none_or(|current| dir.len() > current.len()) {
                best = Some(dir.as_str());
            }
        }
        if let Some(dir) = best {
            return Some(dir.to_string());
        }
        let parts: Vec<&str> = file.split('/').collect();
        parts
            .windows(3)
            .position(|w| w[0] == "src" && matches!(w[2], "kotlin" | "java"))
            .map(|at| parts[..at].join("/"))
    }

    // ------------------------------------------------------------ rank 1

    fn resolve_chain_qualified(
        &self,
        file: &str,
        language: &str,
        package: &str,
        scope: Option<usize>,
        name: &str,
        namespace: Namespace,
    ) -> NameVerdict {
        let mut segments = name.split('.');
        let head = segments.next().unwrap_or(name);
        let rest: Vec<&str> = segments.collect();
        let head_verdict = match self.resolve_lexical(
            file,
            language,
            package,
            scope,
            head,
            Namespace::Type,
            false,
            false,
        ) {
            NameVerdict::Unbound => self.resolve_lexical(
                file,
                language,
                package,
                scope,
                head,
                Namespace::Value,
                false,
                false,
            ),
            found => found,
        };
        match head_verdict {
            NameVerdict::Unbound => {
                let rows: Vec<&JvmDecl> = self
                    .jvm_decls(name)
                    .into_iter()
                    .filter(|row| kind_in(row.kind, namespace) && visible_from(row, file))
                    .collect();
                if let Some(verdict) = self.verdict_from_rows(file, &rows, namespace) {
                    return verdict;
                }
                if namespace != Namespace::Type {
                    return NameVerdict::Unbound;
                }
                let segments: Vec<&str> = name.split('.').collect();
                let in_repo = (1..segments.len()).any(|split| {
                    let prefix = segments[..split].join(".");
                    self.jvm_known_packages.contains(&prefix)
                        || self.jvm_decl_by_fqn.contains_key(prefix.as_str())
                });
                if in_repo {
                    NameVerdict::MaybeExternal
                } else {
                    NameVerdict::External(name.to_string())
                }
            }
            NameVerdict::External(fqn) => {
                NameVerdict::External(format!("{fqn}.{}", rest.join(".")))
            }
            NameVerdict::Decl(id) => self.walk_members(file, id, &rest, namespace),
            other => other,
        }
    }

    fn walk_members(
        &self,
        file: &str,
        start: DeclId,
        rest: &[&str],
        namespace: Namespace,
    ) -> NameVerdict {
        let mut current = start;
        for (index, segment) in rest.iter().enumerate() {
            let last = index + 1 == rest.len();
            let Some(owner) = self.jvm_row_of(&current) else {
                return NameVerdict::Unbound;
            };
            if !is_type_kind(self.jvm_decl_rows[owner].kind) {
                return NameVerdict::Unbound;
            }
            let wanted = if last { namespace } else { Namespace::Type };
            match self.member_rank(file, owner, segment, wanted) {
                Some(NameVerdict::Decl(id)) if !last => current = id,
                Some(verdict) if last => return verdict,
                Some(NameVerdict::MaybeExternal) => return NameVerdict::MaybeExternal,
                _ => return NameVerdict::Unbound,
            }
        }
        NameVerdict::Decl(current)
    }
}

/// Whether a declaration may be named from `file`: a Kotlin top-level
/// declaration the extractor marks not exported is private to its own file.
fn visible_from(row: &JvmDecl, file: &str) -> bool {
    !row.private_to_file || &*row.id.file == file
}
