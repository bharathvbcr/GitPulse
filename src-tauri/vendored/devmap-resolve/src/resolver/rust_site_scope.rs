//! Whether a Rust name is in scope at one call site.
//!
//! The model, as far as this resolver needs it (the Rust reference's name
//! resolution, reduced):
//!
//! 1. A module - a file, an inline `mod`, a `#[path]` child - is a namespace
//!    boundary. Code in it sees the names declared or imported IN THAT MODULE
//!    and the preludes. It does not see its parent's, ancestors' or siblings'
//!    names; those need a path (`super::x`, `crate::..`) or an import
//!    (`use super::*`, which brings the parent's names in).
//! 2. A block (a function body, a nested block, a closure body) is a scope
//!    inside its module. Items and `use`s written in a block are visible in that
//!    block and the blocks nested in it, whatever their order, and shadow the
//!    enclosing scopes' names. The walk outward stops at the module boundary.
//! 3. In one scope, a declared item or a named import shadows a glob import. Two
//!    globs that provide one name make it ambiguous, so a reader that cannot
//!    see every publisher must not pick one confidently.
//! 4. A glob publishes only what is visible to the importing module: private
//!    items to their own module and its descendants, `pub(super)` to the parent
//!    module and its descendants, `pub(in path)` to that module and its
//!    descendants, `pub(crate)` and `pub` to everyone.
//! 5. A macro invoked in item or statement position can declare items and `use`s
//!    in the scope that holds it, and the index cannot expand it.
//!
//! The walk outward from a call site asks, at each scope in turn:
//!
//! * (a) does it declare the name, or import it by name? That answers.
//! * (c) otherwise, does it hold a macro invocation that could emit the name?
//!   Then the answer is `Unknown` and the walk stops. [`macro_providers`] lists the
//!   macros of other crates taken to emit nothing, and only while nothing in the
//!   crate could have rebound the name or its path (see [`CrateMacros`]). A
//!   `macro_rules!` of the crate itself emits nothing when no definition of the
//!   name holds a token that can declare one (an item keyword, `use`, `let`),
//!   the invocation's own tokens hold none either, every macro either of them
//!   invokes is silent in turn, and nothing but the crate's definition can be
//!   what the name means there ([`Resolver::rust_crate_macro_is_inert`]). An attribute
//!   macro on a block item, or on a `use`, `mod` or `extern crate` item, counts
//!   as a macro in the scope that holds it. A macro is silent only when no glob
//!   import visible at the call may bring a macro of that name into scope (see
//!   [`Resolver::rust_glob_brings`]): a glob of std/core/alloc cannot, a glob of
//!   an indexed crate can when that crate defines or exports the name, and a glob
//!   the index cannot follow (a crate that is not indexed, an unresolved path)
//!   can. Three cases never ask, each settled with rustc 1.99.1 (the record is
//!   `rust/testdata/rust-compile-fail/check.sh`):
//!   - a name of the std prelude's macros, where the implicit prelude has it
//!     ([`CrateMacros::prelude_binds`]): a glob that brings a macro of the same
//!     name is `E0659` ("`println` is ambiguous ... a glob import and an outer
//!     scope"), so a crate that builds has none. `#![no_std]` leaves only the core
//!     macros in the prelude (a glob's `println!` compiles and wins), and
//!     `#![no_implicit_prelude]` only the builtins `assert`, `panic`,
//!     `unreachable` and `format_args`; `#[macro_use] extern crate alloc/std`
//!     brings `vec`/`format` (all) back;
//!   - a name the chain imports explicitly, unless a `cfg` that does not also
//!     enclose the call sits on the import: an explicit import shadows a glob in
//!     its scope (the glob is reported unused) and is `E0659` against one in an
//!     inner scope;
//!   - a pathed call (`log::info!`): it never looks the bare name up, and a glob
//!     that brings a module or crate named like its root is `E0659` against the
//!     extern prelude, in a block glob too. Where there is no extern prelude
//!     (`#![no_implicit_prelude]`) the root must be bound by an `extern crate`
//!     item.
//! * (b) otherwise, does it hold a glob import the index cannot prove does NOT
//!   provide the name? In a block that is `Unknown` and the walk stops; at the
//!   module level the glob is `Glob` and the file-wide bindings say whether it
//!   bound the name. A glob is provably irrelevant only when its source module
//!   is indexed, parsed cleanly, holds no item macro and no private glob, and
//!   neither it nor the globs it re-exports publish the name
//!   ([`Resolver::compute_rust_glob_names`]).
//! * (d) only then does the walk continue outward.
//!
//! Every "could not prove" is `Unknown`; none becomes an outer or a default
//! origin.
//!
//! The extractor files an inline module's items, and the items of a function
//! body, under the file's own namespace, so the symbol table cannot say any of
//! this. `Extraction::rust_scope_facts` records where each module body and
//! item-holding block sits; every declaration and import is filed by the
//! innermost one containing its first byte, and a call site asks which scope it
//! is in. A file whose facts are absent (an extraction written before they
//! existed, or a walk cut short) is `Unknown`, and Unknown never yields a
//! confident edge.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

use super::deps::{self, Fingerprint, TableId, TrackedMap};

use devmap_extract::model::{
    cfg_canonical, rust_mod_declaration_name, ExtractedCall, ExtractedImport, Extraction,
    RustExternCrate, RustScopeKind, SymbolKind, WiringKind, RUST_MACRO_FACTS_VERSION,
};
use devmap_extract::{RustCrateManifest, RustDependency};

use super::{LangFamily, ReexportGlobCutoff, Resolution, ResolvedImportTarget, Resolver};

/// The crates whose macro of this name is the real one, for the macros taken to
/// emit no item and no `use` (and, for `thread_local!`, none but the `static`s it
/// names). The one place the list lives. `None` for every other macro.
fn macro_providers(name: &str) -> Option<&'static [&'static str]> {
    const STD: &[&str] = &["std", "core", "alloc"];
    const LOG: &[&str] = &["log", "tracing"];
    const ERR: &[&str] = &["anyhow", "eyre"];
    match name {
        "print" | "println" | "eprint" | "eprintln" | "format" | "format_args" | "write"
        | "writeln" | "vec" | "assert" | "assert_eq" | "assert_ne" | "debug_assert"
        | "debug_assert_eq" | "debug_assert_ne" | "matches" | "panic" | "todo"
        | "unimplemented" | "unreachable" | "dbg" | "thread_local" => Some(STD),
        "trace" | "debug" | "info" | "warn" | "error" => Some(LOG),
        "event" => Some(&["tracing"]),
        "bail" | "ensure" => Some(ERR),
        _ => None,
    }
}

/// The std macros that expand to an expression and are not in
/// [`macro_providers`]: they are met inside another macro's tokens, never asked
/// about as a statement of their own. `is_the_preludes` says whether the bare
/// name can only be the std one where it is invoked.
fn rust_builtin_expression_macro(name: &str, is_the_preludes: impl Fn(&str) -> bool) -> bool {
    matches!(
        name,
        "concat"
            | "stringify"
            | "line"
            | "column"
            | "file"
            | "module_path"
            | "env"
            | "option_env"
            | "cfg"
            | "include_str"
            | "include_bytes"
    ) && is_the_preludes(name)
}

/// Whether `name` is a macro [`macro_providers`] lists.
pub(super) fn is_silent_macro_name(name: &str) -> bool {
    macro_providers(name).is_some()
}

/// Whether the crate named `root` is one that owns the macro `name`.
pub(super) fn macro_owned_by(name: &str, root: &str) -> bool {
    macro_providers(name).is_some_and(|providers| providers.contains(&root))
}

/// The key of the Rust files no manifest governs. They are one crate for the
/// purpose of "what could rebind a macro", which merges what a real split would
/// keep apart (more names defined, more imports, more `#[macro_use]`: the
/// cautious direction), and their dependencies are unknown, so no macro of a
/// dependency crate (`log`, `tracing`, `anyhow`, `eyre`) is silent in them.
pub(super) const NO_MANIFEST: &str = "<no-manifest>";

/// What could rebind a macro name inside one crate. A crate whose files do not
/// all record their macros is `complete: false`, and no macro of it is silent.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub(super) struct CrateMacros {
    pub(super) complete: bool,
    /// Every `macro_rules!` name of the crate.
    pub(super) defined: BTreeSet<String>,
    /// Names a `use` imports from anywhere but the crate that owns the macro.
    pub(super) rebound: BTreeSet<String>,
    /// The `macro_rules!` names every definition of which, in every file of
    /// the crate, declares nothing by itself, each with the macros those
    /// definitions invoke (see `devmap_extract::model::RustInertMacro`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) inert: BTreeMap<String, BTreeSet<String>>,
    /// Every name a `use` of the crate binds, other than `use crate::name;` of
    /// that same name: a macro of the crate's own name brought in from
    /// somewhere else is not the crate's definition.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub(super) use_bound: BTreeSet<String>,
    /// Path roots that a local item may stand for: a module of the crate, or a
    /// `use .. as` of a std/log/tracing/anyhow/eyre name.
    pub(super) shadowed_roots: BTreeSet<String>,
    /// A `#[macro_use]` sits on something this crate's facts cannot account for:
    /// not an `extern crate` item, not an inline module, and not an out-of-line
    /// module whose file is indexed (a `#[path]` module, a module in a block, or a
    /// module whose file the index does not hold).
    pub(super) macro_use: bool,
    /// A file of the crate carries `#![no_std]` (possibly through `cfg_attr`).
    pub(super) no_std: bool,
    /// A file of the crate carries `#![no_implicit_prelude]`; taken as holding for
    /// the whole crate.
    pub(super) no_implicit_prelude: bool,
    /// Every `extern crate` item of the crate.
    pub(super) externs: Vec<RustExternCrate>,
    /// The dependencies the crate's manifest names; `None` when no manifest
    /// governs it (see [`NO_MANIFEST`]), which is "unknown", not "none".
    pub(super) dependencies: Option<Vec<RustDependency>>,
    /// Every name the crate's files export (`pub use a::b as name`).
    pub(super) exported_names: BTreeSet<String>,
    /// Every `pub use path::*` of the crate, as `(file, path)`.
    pub(super) glob_reexports: Vec<(String, String)>,
    /// The files of the crate that did not parse cleanly. While there is one,
    /// the crate may export names (a declarative `macro`, which the grammar does
    /// not read) the index never saw.
    pub(super) parse_gaps: BTreeSet<String>,
}

impl CrateMacros {
    /// The packages the crate's manifest says `local` is; `None` when the name
    /// is not a dependency or the package is not known.
    fn dependency_packages(&self, local: &str) -> Vec<Option<String>> {
        let Some(dependencies) = &self.dependencies else {
            return vec![None];
        };
        let found: Vec<Option<String>> = dependencies
            .iter()
            .filter(|dependency| dependency.name == local)
            .map(|dependency| dependency.package_name().map(str::to_string))
            .collect();
        if found.is_empty() {
            vec![None]
        } else {
            found
        }
    }

    /// The packages an `extern crate original;` item names.
    pub(super) fn extern_packages(&self, original: &str) -> Vec<Option<String>> {
        match original {
            "std" | "core" | "alloc" => vec![Some(original.to_string())],
            "self" => vec![None],
            other => self.dependency_packages(other),
        }
    }

    /// The packages a path root may stand for in this crate: what its manifest
    /// and its `extern crate` items say, and "unknown" when a local item may
    /// stand for it. Every candidate counts, because one crate's files are
    /// read together. Empty is never returned.
    pub(super) fn root_packages(&self, root: &str) -> Vec<Option<String>> {
        let mut out: Vec<Option<String>> = Vec::new();
        for item in self
            .externs
            .iter()
            .filter(|item| item.alias.as_deref().unwrap_or(&item.name) == root)
        {
            out.extend(self.extern_packages(&item.name));
        }
        if out.is_empty() {
            if matches!(root, "std" | "core" | "alloc") {
                out.push(Some(root.to_string()));
            } else {
                out.extend(self.dependency_packages(root));
            }
        }
        if self.shadowed_roots.contains(root) {
            out.push(None);
        }
        out
    }

    /// Whether the macro `name` is in the crate's macro prelude, so that a glob
    /// import cannot bring a different one (rustc: `E0659`). The std macros are,
    /// except that `#![no_std]` has only the core ones and
    /// `#![no_implicit_prelude]` only the builtins; `#[macro_use] extern crate
    /// std` and (for `vec`, `format`) `alloc` add theirs back in a `no_std` crate.
    pub(super) fn prelude_binds(&self, name: &str) -> bool {
        if !macro_owned_by(name, "std") {
            return false;
        }
        if self.no_implicit_prelude {
            return matches!(name, "assert" | "panic" | "unreachable" | "format_args");
        }
        if !self.no_std {
            return true;
        }
        const CORE: &[&str] = &[
            "assert",
            "assert_eq",
            "assert_ne",
            "debug_assert",
            "debug_assert_eq",
            "debug_assert_ne",
            "panic",
            "matches",
            "write",
            "writeln",
            "todo",
            "unreachable",
            "unimplemented",
            "format_args",
        ];
        CORE.contains(&name)
            || self
                .externs
                .iter()
                .filter(|item| item.macro_use)
                .any(|item| match item.name.as_str() {
                    "std" => true,
                    "alloc" => matches!(name, "vec" | "format"),
                    _ => false,
                })
    }

    /// Whether `root` is, everywhere in this crate, a crate that owns the macro
    /// `name`. A crate in the workspace that bears the owner's package name is
    /// taken to be it; a renamed dependency, an alias of another crate and a
    /// name no manifest declares are not.
    pub(super) fn root_owns_macro(&self, name: &str, root: &str) -> bool {
        self.root_packages(root)
            .iter()
            .all(|package| package.as_deref().is_some_and(|p| macro_owned_by(name, p)))
    }
}

/// The key of the crate a file belongs to: the directory of the nearest
/// manifest above it, or [`NO_MANIFEST`]. The manifest pass is the one owner of
/// crate membership and dependency names; see [`devmap_extract::owning_rust_crate`].
pub(super) fn rust_crate_key_in(manifests: &[RustCrateManifest], file: &str) -> String {
    devmap_extract::owning_rust_crate(manifests, file)
        .map_or_else(|| NO_MANIFEST.to_string(), |manifest| manifest.dir.clone())
}

/// Where a use of a name inside a file comes from, as far as that file's own
/// scopes say.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RustOrigin {
    /// A declaration in scope: in the site's block, an enclosing block, or the
    /// site's module (including one reached through `use super::*` or a
    /// `use` path that names an item of this same file).
    Own,
    /// An explicit `use path::Name;` in scope that names another file.
    Named,
    /// Neither, but a glob import is in the site's module and may bring the
    /// name in.
    Glob,
    /// A `mod name;` declaration in scope.
    Mod,
    /// Nothing in scope binds the name.
    Absent,
    /// The scopes of the file are not known, or are known but not enough to say:
    /// a macro or a glob nearer than any answer may provide the name.
    Unknown,
}

/// Where a name is used: a byte offset in the file.
#[derive(Debug, Clone, Copy)]
pub(super) struct Site {
    pub pos: usize,
}

impl Site {
    pub(super) fn of(pos: usize) -> Self {
        Self { pos }
    }
}

/// The visibility of an item.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
pub(super) enum RustVis {
    /// `pub`: visible everywhere.
    Public,
    /// `pub(crate)` or `pub(in crate)`: visible across the declaring crate(s).
    Crate,
    /// `pub(super)` or `pub(in super)`: visible to the parent module and its descendants.
    Super,
    /// Explicit `pub(self)` or `pub(in self)`: visible to the declaring module and its descendants.
    SelfOnly,
    /// Unannotated non-`pub` item: module-private like `SelfOnly`.
    Private,
    /// `pub(in path)`, normalized (`crate::x`, `super::super`, etc.).
    In(String),
    /// Restricted by `WiringKind::ModulePrivateScope` without a retained modifier (legacy facts):
    /// crate-confined.
    Unknown,
}

impl RustVis {
    pub(super) fn from_restricted_text(text: &str) -> Self {
        let trimmed = text.trim();
        match trimmed {
            "pub(crate)" => Self::Crate,
            "pub(super)" => Self::Super,
            "pub(self)" => Self::SelfOnly,
            _ => match trimmed
                .strip_prefix("pub(in")
                .and_then(|rest| rest.strip_suffix(')'))
                .map(str::trim)
            {
                Some("self") => Self::SelfOnly,
                Some("crate") => Self::Crate,
                Some("super") => Self::Super,
                Some(path) if !path.is_empty() => Self::In(path.to_string()),
                _ => Self::SelfOnly,
            },
        }
    }

    pub(super) fn label(&self) -> String {
        match self {
            Self::Public => "pub".to_string(),
            Self::Crate => "pub(crate)".to_string(),
            Self::Super => "pub(super)".to_string(),
            Self::SelfOnly | Self::Private => "pub(self)".to_string(),
            Self::In(path) => format!("pub(in {path})"),
            Self::Unknown => "restricted".to_string(),
        }
    }
}

/// Three-valued visibility verdict: provably visible, provably hidden (with reason),
/// or unprovable (missing facts / unresolvable path).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum RustVisResult {
    Visible,
    Hidden { reason: String },
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub(super) struct RustDecl {
    scope: usize,
    pub(super) vis: RustVis,
    cfg_gated: bool,
}

impl RustDecl {
    pub(super) fn scope_id(&self) -> usize {
        self.scope
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct NamedImport {
    scope: usize,
    /// Start byte of the import, the key of its binding in the resolver.
    at: usize,
    imported: String,
    /// The scope this path names when it stays inside the file.
    in_file_target: Option<usize>,
    /// Module specifier as written, for cross-file inline-module fallback.
    specifier: String,
    cfg_gated: bool,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct GlobImport {
    scope: usize,
    /// Enclosing modules climbed by `use super::*` that stay inside the file;
    /// `None` for a glob that names another file.
    in_file_supers: Option<usize>,
    /// Start byte of the import, the key of what it provides in the resolver.
    at: usize,
    /// The module path as written (`dep`, `crate::prelude`, `super`).
    specifier: String,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct Scope {
    module: bool,
    name: String,
    start: usize,
    end: usize,
    parent: Option<usize>,
    cfg_gated: bool,
    twin_cfg: bool,
}

/// Traits the 2021 prelude puts in scope in every module (`std::prelude::rust_2021`).
/// A trait not declared in the index and named here is in scope without a `use`.
const RUST_PRELUDE_TRAITS: &[&str] = &[
    "Clone",
    "Copy",
    "Send",
    "Sized",
    "Sync",
    "Unpin",
    "Drop",
    "Fn",
    "FnMut",
    "FnOnce",
    "AsMut",
    "AsRef",
    "From",
    "Into",
    "DoubleEndedIterator",
    "ExactSizeIterator",
    "Extend",
    "IntoIterator",
    "Iterator",
    "Default",
    "Eq",
    "Ord",
    "PartialEq",
    "PartialOrd",
    "ToOwned",
    "ToString",
    "TryFrom",
    "TryInto",
    "FromIterator",
];

/// One `impl` or `trait` block that declares a method (`R-inherent`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(super) struct RustImplRecord {
    pub(super) owner: String,
    pub(super) symbol: String,
    pub(super) kind: devmap_extract::model::RustImplKind,
    /// The inline module path the block sits in; empty for the file module.
    pub(super) module: String,
    /// True when the inherent `impl`'s self type has generic type arguments.
    pub(super) specialized: bool,
}

/// Result of picking a Rust method under `R-inherent`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum RustPick {
    One((String, String)),
    None,
    Abstain(String),
}

/// Answer of `rust_item_origin` for `Type::assoc_fn()` / `Self::assoc_fn()` /
/// barrel lookups.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum RustOriginOutcome {
    One((String, String)),
    Unknown,
    Abstain(&'static str),
}

impl RustOriginOutcome {
    pub(super) fn one(self) -> Option<(String, String)> {
        match self {
            RustOriginOutcome::One(pair) => Some(pair),
            RustOriginOutcome::Unknown | RustOriginOutcome::Abstain(_) => None,
        }
    }
}

/// Per-file memoization cache created inside `resolve_pass` so repeated calls
/// like `Store::new()` / `From::from()` in one file reuse their `OriginWalk`
/// and `R-inherent` answers without cross-thread synchronization.
#[derive(Default)]
pub(super) struct RustPathCache<'a> {
    origins: BTreeMap<(usize, &'a str), RustOriginOutcome>,
    picks: BTreeMap<(usize, &'a str, &'a str, &'a str), RustPick>,
}

/// The names a block glob might provide, each with the one declaration it comes
/// from (`None` when that is not one declaration the index names).
pub(super) type GlobNames = BTreeMap<String, Option<(String, String)>>;

/// What the index can say about one glob import and one name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum GlobAnswer {
    /// The glob provably cannot provide the name.
    Irrelevant,
    /// The glob provably provides it, from one declaration.
    Provides,
    /// It may, or the index cannot say.
    Unknown,
}

/// What a lookup found.
pub(super) struct Lookup {
    pub(super) origin: RustOrigin,
    /// The block glob that provably provides the name, when that is the answer.
    pub(super) glob_at: Option<usize>,
    /// `(import start, local name)` of the named import that answered.
    pub(super) import_at: Option<(usize, String)>,
    /// `R-cfg` abstention reason when multiple cfg-gated arms disagree or a
    /// gated import shares a scope with a glob/ungated arm.
    pub(super) abstain: Option<&'static str>,
    /// The scope of this file whose declaration answered, when the origin is
    /// [`RustOrigin::Own`].
    pub(super) own_scope: Option<usize>,
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub(super) struct RustFileScope {
    known: bool,
    /// Index 0 is the file's own module.
    scopes: Vec<Scope>,
    decls: BTreeMap<String, Vec<RustDecl>>,
    /// Out-of-line `mod name;` declarations indexed by `name -> [scope_id]`.
    mod_decls: BTreeMap<String, Vec<usize>>,
    /// Visibility declarations indexed by canonical symbol qualified name (including methods).
    item_vis: BTreeMap<String, Vec<RustDecl>>,
    named: BTreeMap<String, Vec<NamedImport>>,
    globs: Vec<GlobImport>,
    cfg_spans: Vec<(usize, usize)>,
    cfg_attr_spans: Vec<(usize, usize)>,
    absorbed_super_sites: Vec<(usize, usize)>,
    /// Scopes that hold a macro invocation which may emit items or `use`s.
    macro_scopes: BTreeSet<usize>,
    /// `(scope, identity)` of every declaration of a name the file declares
    /// under more than one identity outside a type: `fn scratch()` in two
    /// inline test modules. Empty for every other name, whose one identity the
    /// symbol table already has.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    namesakes: BTreeMap<String, Vec<(usize, String)>>,
    /// The `static`s a `thread_local!` written in the file's own module names.
    /// They are no symbols, so a glob of the file publishes names the symbol
    /// table does not hold; a reader of the glob takes each as present and
    /// unknown.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    root_macro_statics: BTreeSet<String>,
    /// Names the file re-exports from elsewhere (`pub use a::b;`,
    /// `pub use a::b as c;`); its own `pub` items are in `decls`.
    exports: BTreeSet<String>,
}

/// What another file can learn from a file's scopes.
///
/// No byte offset goes in, so an edit that only moves text leaves the file's
/// readers alone. A position is looked up in the scopes of the file it was read
/// from, and that file is resolved again whenever it is edited. Another file asks
/// which scopes there are and what each holds, and it follows an import, a glob
/// or a scope of this one from where that stands: what a lookup there answers is
/// hashed in place of the position. The target of an import and the names a
/// block glob provides it reads from `rust_import_targets` and
/// `rust_glob_names` under the position of the `use`: when that moves the entry
/// goes, and the reader with it.
///
/// Every field is named, so a new one has to be placed on one side or the other.
impl Fingerprint for RustFileScope {
    fn fingerprint(&self, h: &mut deps::DetHasher) {
        let Self {
            known,
            scopes,
            decls,
            mod_decls,
            item_vis,
            named,
            globs,
            cfg_spans,
            cfg_attr_spans,
            absorbed_super_sites: _,
            macro_scopes,
            namesakes,
            root_macro_statics,
            exports,
        } = self;
        deps::fingerprint_debug(
            &(
                (known, decls, mod_decls, item_vis),
                (macro_scopes, namesakes, root_macro_statics, exports),
            ),
            h,
        );
        let standing = |at: usize| {
            (
                self.scope_at(at),
                self.absorbed_super_at(at),
                // Which `cfg`s a position is under, so that two positions
                // compare as they do in the file.
                cfg_spans
                    .iter()
                    .chain(cfg_attr_spans)
                    .enumerate()
                    .filter(|(_, (from, to))| *from <= at && at < *to)
                    .map(|(index, _)| index)
                    .collect::<Vec<_>>(),
            )
        };
        scopes.len().fingerprint(h);
        for Scope {
            module,
            name,
            start,
            end: _,
            parent,
            cfg_gated,
            twin_cfg,
        } in scopes
        {
            deps::fingerprint_debug(
                &(module, name, parent, cfg_gated, twin_cfg, standing(*start)),
                h,
            );
        }
        named.len().fingerprint(h);
        for (local, imports) in named {
            local.fingerprint(h);
            imports.len().fingerprint(h);
            for NamedImport {
                scope,
                at,
                imported,
                in_file_target,
                specifier,
                cfg_gated,
            } in imports
            {
                deps::fingerprint_debug(
                    &(
                        scope,
                        imported,
                        in_file_target,
                        specifier,
                        cfg_gated,
                        standing(*at),
                    ),
                    h,
                );
            }
        }
        globs.len().fingerprint(h);
        for GlobImport {
            scope,
            in_file_supers,
            at,
            specifier,
        } in globs
        {
            deps::fingerprint_debug(&(scope, in_file_supers, specifier, standing(*at)), h);
        }
    }
}

fn leading_supers(raw_import: &str) -> usize {
    let text = raw_import.trim();
    let text = text
        .split_once("use ")
        .map_or(text, |(_, rest)| rest)
        .trim_start();
    text.split("::")
        .take_while(|segment| segment.trim() == "super")
        .count()
}

impl RustFileScope {
    fn record_legacy_visibility(&mut self, ext: &Extraction) {
        let mut restricted_targets: BTreeSet<&str> = BTreeSet::new();
        for annotation in &ext.wiring {
            if annotation.kind == WiringKind::ModulePrivateScope {
                restricted_targets.insert(annotation.target_symbol.as_str());
            }
        }
        let file_names: BTreeSet<&str> = ext
            .symbols
            .iter()
            .map(|sym| sym.qualified_name.as_str())
            .collect();
        for sym in &ext.symbols {
            if matches!(
                sym.kind,
                SymbolKind::File | SymbolKind::Module | SymbolKind::Field
            ) {
                continue;
            }
            let vis = if restricted_targets.contains(sym.qualified_name.as_str()) {
                RustVis::Unknown
            } else if !sym.is_exported && sym.kind != SymbolKind::Method {
                RustVis::Private
            } else {
                continue;
            };
            let decl = RustDecl {
                scope: 0,
                vis,
                cfg_gated: false,
            };
            self.item_vis
                .entry(sym.qualified_name.clone())
                .or_default()
                .push(decl.clone());
            let canonical = cfg_canonical(&sym.qualified_name, &file_names);
            if canonical != sym.qualified_name {
                self.item_vis
                    .entry(canonical.to_string())
                    .or_default()
                    .push(decl);
            }
        }
    }

    /// The structure of the file: its scopes, declarations and imports. Whether
    /// the macro invocations in it can declare names is decided afterwards by
    /// [`Self::apply_macros`], which needs every file and manifest indexed.
    pub(super) fn build(ext: &Extraction) -> Self {
        let mut scope = Self {
            scopes: vec![Scope {
                module: true,
                name: String::new(),
                start: 0,
                end: usize::MAX,
                parent: None,
                cfg_gated: false,
                twin_cfg: false,
            }],
            ..Self::default()
        };
        let Some(facts) = ext.rust_scope_facts.as_ref() else {
            scope.record_legacy_visibility(ext);
            return scope;
        };
        // Facts written before macros were recorded, or by an older reading of
        // them, cannot say which scopes hold one: absence in them is not "none".
        let Some(macro_facts) = facts
            .macros
            .as_ref()
            .filter(|macros| macros.facts_version >= RUST_MACRO_FACTS_VERSION)
        else {
            scope.record_legacy_visibility(ext);
            return scope;
        };
        scope.known = true;
        scope.cfg_spans = facts.cfg_spans.clone();
        scope.cfg_attr_spans = facts.cfg_attr_spans.clone();
        scope.absorbed_super_sites = facts.absorbed_super_sites.clone();
        scope.exports = ext
            .exports
            .iter()
            .filter(|export| {
                export.module_specifier.is_some()
                    && export.exported_name != "*"
                    && !export.exported_name.is_empty()
            })
            .map(|export| export.exported_name.clone())
            .collect();
        // `facts.scopes` is in source order, so a scope's parent is the nearest
        // earlier one that contains it.
        for span in &facts.scopes {
            let parent = (0..scope.scopes.len())
                .rev()
                .find(|&i| scope.scopes[i].start <= span.start && span.end <= scope.scopes[i].end);
            let cfg_gated = span.kind == RustScopeKind::Module && scope.is_under_cfg(span.start);
            scope.scopes.push(Scope {
                module: span.kind == RustScopeKind::Module,
                name: span.name.clone(),
                start: span.start,
                end: span.end,
                parent,
                cfg_gated,
                twin_cfg: false,
            });
        }
        for i in 1..scope.scopes.len() {
            if !scope.scopes[i].module
                || !scope.scopes[i].cfg_gated
                || scope.scopes[i].name.is_empty()
            {
                continue;
            }
            let parent_mod = scope.scopes[i].parent.map(|p| scope.module_of(p));
            let twin_count = (1..scope.scopes.len())
                .filter(|&j| {
                    scope.scopes[j].module
                        && scope.scopes[j].cfg_gated
                        && scope.scopes[j].name == scope.scopes[i].name
                        && scope.scopes[j].parent.map(|p| scope.module_of(p)) == parent_mod
                })
                .count();
            if twin_count > 1 {
                scope.scopes[i].twin_cfg = true;
            }
        }
        for call in &macro_facts.calls {
            if !call.declares.is_empty() && scope.scope_at(call.start) == 0 {
                scope
                    .root_macro_statics
                    .extend(call.declares.iter().cloned());
            }
        }
        // An attribute macro can emit items and `use`s beside its item.
        for attr in &macro_facts.attrs {
            let at = scope.scope_at(attr.start);
            scope.macro_scopes.insert(at);
        }
        let kinds: BTreeMap<&str, SymbolKind> = ext
            .symbols
            .iter()
            .map(|sym| (sym.qualified_name.as_str(), sym.kind))
            .collect();
        let file_names: BTreeSet<&str> = kinds.keys().copied().collect();
        let sym_chain: BTreeMap<&str, Vec<String>> = ext
            .symbols
            .iter()
            .map(|sym| {
                let chain = scope.inline_chain_at(sym.span.start_byte);
                (sym.qualified_name.as_str(), chain)
            })
            .collect();
        let inherent_method_spans: BTreeSet<(usize, usize)> = facts
            .method_impls
            .iter()
            .filter(|m| matches!(m.kind, devmap_extract::model::RustImplKind::Inherent))
            .map(|m| (m.span.start_byte, m.span.end_byte))
            .collect();
        for sym in &ext.symbols {
            if matches!(
                sym.kind,
                SymbolKind::File | SymbolKind::Module | SymbolKind::Field
            ) {
                continue;
            }
            let Some((file, within)) = sym.qualified_name.split_once("::") else {
                continue;
            };
            let is_type_member = if let Some((parent, _)) = within.rsplit_once('.') {
                let parent_qualified = format!("{file}::{parent}");
                !matches!(
                    kinds.get(parent_qualified.as_str()),
                    Some(SymbolKind::Function | SymbolKind::Method)
                )
            } else {
                false
            };
            let restricted = facts
                .restricted_visibility
                .iter()
                .find(|(at, _)| *at == sym.span.start_byte)
                .map(|(_, text)| RustVis::from_restricted_text(text));
            let vis = if let Some(vis) = restricted {
                vis
            } else if !sym.is_exported {
                // Trait-impl and trait-decl methods cannot bear `pub` in Rust;
                // non-exported inherent methods are module-private.
                if is_type_member
                    && sym.kind == SymbolKind::Method
                    && !inherent_method_spans.contains(&(sym.span.start_byte, sym.span.end_byte))
                {
                    RustVis::Public
                } else {
                    RustVis::Private
                }
            } else {
                RustVis::Public
            };
            let at = scope.scope_at(sym.span.start_byte);
            let cfg_gated =
                scope.is_under_cfg(sym.span.start_byte) || scope.is_in_gated_twin_module(at);
            let decl = RustDecl {
                scope: at,
                vis,
                cfg_gated,
            };
            scope
                .item_vis
                .entry(sym.qualified_name.clone())
                .or_default()
                .push(decl.clone());
            let canonical = cfg_canonical(&sym.qualified_name, &file_names);
            if canonical != sym.qualified_name
                && sym_chain.get(canonical) == sym_chain.get(sym.qualified_name.as_str())
            {
                scope
                    .item_vis
                    .entry(canonical.to_string())
                    .or_default()
                    .push(decl.clone());
            }
            if !is_type_member {
                scope.decls.entry(sym.name.clone()).or_default().push(decl);
                // The identity the index files this declaration under: a
                // `#[cfg]` copy in the same module is its base, a namesake in
                // another module is itself.
                let identity = if canonical != sym.qualified_name
                    && sym_chain.get(canonical) == sym_chain.get(sym.qualified_name.as_str())
                {
                    canonical
                } else {
                    sym.qualified_name.as_str()
                };
                let seen = scope.namesakes.entry(sym.name.clone()).or_default();
                if !seen.iter().any(|(s, id)| *s == at && id == identity) {
                    seen.push((at, identity.to_string()));
                }
            }
        }
        scope
            .namesakes
            .retain(|_, decls| decls.iter().any(|(_, identity)| *identity != decls[0].1));
        for imp in &ext.imports {
            let at = scope.scope_at(imp.span.start_byte);
            if let Some(mod_name) = rust_mod_declaration_name(&imp.raw_import) {
                scope
                    .mod_decls
                    .entry(mod_name.to_string())
                    .or_default()
                    .push(at);
                continue;
            }
            let supers = leading_supers(&imp.raw_import);
            let climbed = scope.climb(scope.module_of(at), supers);
            if imp.alias.as_deref() == Some(".") {
                let first = imp.module_specifier.split("::").next().unwrap_or("");
                let in_file_supers = (supers > 0
                    && first == "self"
                    && imp.module_specifier == "self"
                    && climbed.is_some())
                .then_some(supers);
                scope.globs.push(GlobImport {
                    scope: at,
                    in_file_supers,
                    at: imp.span.start_byte,
                    specifier: imp.module_specifier.clone(),
                });
                continue;
            }
            let in_file_target = scope.resolve_in_file(at, supers, &imp.module_specifier);
            let cfg_gated =
                scope.is_under_cfg(imp.span.start_byte) || scope.is_in_gated_twin_module(at);
            for (i, imported) in imp.imported_names.iter().enumerate() {
                let local = imp
                    .local_names
                    .get(i)
                    .filter(|local| !local.is_empty())
                    .cloned()
                    .or_else(|| {
                        imp.alias
                            .clone()
                            .filter(|a| imp.imported_names.len() == 1 && a != "." && a != "_")
                    })
                    .unwrap_or_else(|| imported.clone());
                scope.named.entry(local).or_default().push(NamedImport {
                    scope: at,
                    at: imp.span.start_byte,
                    imported: imported.clone(),
                    in_file_target,
                    specifier: imp.module_specifier.clone(),
                    cfg_gated,
                });
            }
        }
        scope
    }

    /// Decide, for each macro invocation of the file, whether it declares
    /// nothing the index cannot see. `silent(scope, at, call)` answers for the
    /// invocation `call`, in scope `at`. A silent invocation declares only
    /// the names it is known to (`thread_local!`'s statics); any other leaves its
    /// scope unanswered for every name.
    pub(super) fn apply_macros(
        &mut self,
        ext: &Extraction,
        silent: &dyn Fn(&RustFileScope, usize, &devmap_extract::model::RustMacroCall) -> bool,
    ) {
        let Some(macro_facts) = ext
            .rust_scope_facts
            .as_ref()
            .and_then(|facts| facts.macros.as_ref())
        else {
            return;
        };
        if !self.known {
            return;
        }
        let verdicts: Vec<(usize, bool)> = macro_facts
            .calls
            .iter()
            .map(|call| {
                let at = self.scope_at(call.start);
                (at, silent(self, at, call))
            })
            .collect();
        for (call, (at, is_silent)) in macro_facts.calls.iter().zip(verdicts) {
            if is_silent {
                for name in &call.declares {
                    let cfg_gated =
                        self.is_under_cfg(call.start) || self.is_in_gated_twin_module(at);
                    self.decls.entry(name.clone()).or_default().push(RustDecl {
                        scope: at,
                        vis: RustVis::SelfOnly,
                        cfg_gated,
                    });
                }
            } else {
                self.macro_scopes.insert(at);
            }
        }
    }

    /// Whether a `cfg` (or `cfg_attr`, for macro-rebinding checks) encloses
    /// the byte `from` but not the byte `to`.
    fn cfg_separates(&self, from: usize, to: usize) -> bool {
        self.cfg_spans
            .iter()
            .chain(self.cfg_attr_spans.iter())
            .any(|(start, end)| *start <= from && from < *end && !(*start <= to && to < *end))
    }

    /// Whether every `cfg` over `import` is one over the whole of the scope
    /// `level` that holds it: `#[cfg(test)] mod tests { use super::h; .. }`.
    /// Wherever anything in that scope is compiled the import is too, so for a
    /// use written there it is no variant and no "may be absent". A gate
    /// written on the `use` itself, on a statement around it, or a module that
    /// has a `cfg` twin of its own name, does not qualify.
    fn gate_covers_scope(&self, import: &NamedImport, level: usize) -> bool {
        import.scope == level
            && !self.is_in_gated_twin_module(level)
            && !self.cfg_separates(import.at, self.scopes[level].start)
    }

    /// Whether `name` is imported by name in `at` or a scope enclosing it up to
    /// its module, for a use written at byte `pos`. An import under a `cfg` that
    /// does not also enclose `pos` may be absent where the call is present, so it
    /// is not an import here.
    pub(super) fn named_import_in_chain(&self, name: &str, at: usize, pos: usize) -> bool {
        let Some(imports) = self.named.get(name) else {
            return false;
        };
        let mut level = at;
        loop {
            if imports
                .iter()
                .any(|import| import.scope == level && !self.cfg_separates(import.at, pos))
            {
                return true;
            }
            if self.scopes[level].module {
                return false;
            }
            match self.scopes[level].parent {
                Some(parent) => level = parent,
                None => return false,
            }
        }
    }

    /// The glob imports that name another file and can reach a use written in
    /// scope `at`: those of its blocks up to its module, and those of the
    /// modules a `use super::*` of that module climbs to inside this file.
    pub(super) fn visible_globs(&self, at: usize) -> Vec<&str> {
        let mut scopes: Vec<usize> = Vec::new();
        let mut level = at;
        loop {
            scopes.push(level);
            if self.scopes[level].module {
                break;
            }
            match self.scopes[level].parent {
                Some(parent) => level = parent,
                None => break,
            }
        }
        let mut modules = vec![self.module_of(at)];
        let mut next = 0;
        while next < modules.len() && modules.len() < 16 {
            let module = modules[next];
            for glob in self.globs.iter().filter(|g| g.scope == module) {
                if let Some(target) = glob
                    .in_file_supers
                    .and_then(|supers| self.climb(module, supers))
                {
                    if !modules.contains(&target) {
                        modules.push(target);
                    }
                }
            }
            next += 1;
        }
        for module in modules {
            if !scopes.contains(&module) {
                scopes.push(module);
            }
        }
        self.globs
            .iter()
            .filter(|g| g.in_file_supers.is_none() && scopes.contains(&g.scope))
            .map(|g| g.specifier.as_str())
            .collect()
    }

    /// Whether any scope enclosing `at` (up to its module) has an in-file
    /// `use super::*` glob reaching an outer module in the same file.
    pub(super) fn has_in_file_super_glob(&self, at: usize) -> bool {
        let mut level = at;
        loop {
            if self
                .globs
                .iter()
                .any(|g| g.scope == level && g.in_file_supers.is_some())
            {
                return true;
            }
            if self.scopes[level].module {
                return false;
            }
            match self.scopes[level].parent {
                Some(parent) => level = parent,
                None => return false,
            }
        }
    }

    /// The innermost scope whose body contains `pos`; 0 is the file itself.
    pub(super) fn scope_at(&self, pos: usize) -> usize {
        if self.scopes.len() <= 1 {
            return 0;
        }
        (1..self.scopes.len())
            .rfind(|&i| self.scopes[i].start <= pos && pos < self.scopes[i].end)
            .unwrap_or(0)
    }

    pub(super) fn has_named_import(&self, name: &str) -> bool {
        self.named.contains_key(name)
    }

    pub(super) fn has_decl_named(&self, name: &str) -> bool {
        self.decls.contains_key(name)
    }

    pub(super) fn is_in_gated_twin_module(&self, mut scope_id: usize) -> bool {
        while scope_id > 0 {
            if self.scopes[scope_id].module && self.scopes[scope_id].twin_cfg {
                return true;
            }
            match self.scopes[scope_id].parent {
                Some(parent) => scope_id = parent,
                None => break,
            }
        }
        false
    }

    /// The `scope_id` of an inline module chain (`[]` -> `0`). Returns `None`
    /// if any segment is missing or split across twin `#[cfg]` modules.
    pub(super) fn module_scope_for_chain(&self, chain: &[String]) -> Option<usize> {
        let mut current = 0usize;
        for seg in chain {
            current = self.child_module(current, seg)?;
        }
        Some(current)
    }

    pub(super) fn module_scope_for_path_str(&self, module: &str) -> Option<usize> {
        if module.is_empty() {
            return Some(0);
        }
        let mut current = 0usize;
        for seg in module.split("::").filter(|s| !s.is_empty()) {
            current = self.child_module(current, seg)?;
        }
        Some(current)
    }

    /// The module that holds `scope`: itself when it is one.
    pub(super) fn module_of(&self, mut scope: usize) -> usize {
        while !self.scopes[scope].module {
            match self.scopes[scope].parent {
                Some(parent) => scope = parent,
                None => return 0,
            }
        }
        scope
    }

    /// `module` climbed `n` modules out, when that stays inside the file.
    fn climb(&self, mut module: usize, n: usize) -> Option<usize> {
        for _ in 0..n {
            module = self.module_of(self.scopes[module].parent?);
        }
        Some(module)
    }

    fn child_module(&self, parent_module: usize, name: &str) -> Option<usize> {
        let mut found: Option<usize> = None;
        for i in 1..self.scopes.len() {
            if self.scopes[i].module
                && self.scopes[i].name == name
                && self.scopes[i]
                    .parent
                    .is_some_and(|p| self.module_of(p) == parent_module)
            {
                if found.is_some() || self.scopes[i].twin_cfg {
                    return None;
                }
                found = Some(i);
            }
        }
        found
    }

    /// The module a `use` path names when every segment is an inline module of
    /// this file; `None` when the path leaves the file or cannot be followed.
    fn resolve_in_file(&self, at: usize, supers: usize, specifier: &str) -> Option<usize> {
        let module = self.module_of(at);
        let mut segments = specifier.split("::");
        let first = segments.next()?;
        let mut current = match first {
            "self" => self.climb(module, supers)?,
            "super" | "crate" | "" => return None,
            name => self.child_module(module, name).or_else(|| {
                // `use super::*; use checkout::pay;` - the glob brings the
                // parent's module names in.
                self.globs
                    .iter()
                    .filter(|g| self.module_of(g.scope) == module)
                    .filter_map(|g| g.in_file_supers)
                    .find_map(|n| {
                        let target = self.climb(module, n)?;
                        self.child_module(target, name)
                    })
            })?,
        };
        for segment in segments {
            current = self.child_module(current, segment)?;
        }
        Some(current)
    }

    /// Whether the file declares `name` anywhere at all, at any depth.
    pub(super) fn declares_anywhere(&self, name: &str) -> bool {
        self.decls.contains_key(name)
    }

    pub(super) fn is_known(&self) -> bool {
        self.known
    }

    /// True when `scope_id`'s enclosing module has at least one glob import
    /// and every such glob is `#[cfg]`-gated, with no intervening block globs
    /// or item/statement macros (e.g. `#[cfg(unix)] use unixy::*; #[cfg(android)] use android::*;`).
    pub(super) fn has_only_cfg_module_globs(&self, mut scope_id: usize) -> bool {
        let mod_scope = self.module_of(scope_id);
        while scope_id != mod_scope {
            if self.macro_scopes.contains(&scope_id)
                || self.globs.iter().any(|g| g.scope == scope_id)
            {
                return false;
            }
            let Some(parent) = self.scopes[scope_id].parent else {
                return false;
            };
            scope_id = parent;
        }
        if self.macro_scopes.contains(&mod_scope) {
            return false;
        }
        let mut saw_glob = false;
        for g in &self.globs {
            if g.scope == mod_scope {
                if !self.is_under_cfg(g.at) {
                    return false;
                }
                saw_glob = true;
            }
        }
        saw_glob
    }

    /// Whether the start byte of an item (a function, impl, module or `use`) sits
    /// under `#[cfg]`.
    pub(super) fn is_under_cfg(&self, start: usize) -> bool {
        self.cfg_spans
            .iter()
            .any(|(from, to)| *from <= start && start < *to)
    }

    /// The declaration of `name` made directly in the file's own module, which
    /// is what a glob import of the file can publish.
    pub(super) fn root_decl(&self, name: &str) -> Option<&RustDecl> {
        self.decls.get(name)?.iter().find(|decl| decl.scope == 0)
    }

    /// Every item declared at the root of the file, with its visibility.
    pub(super) fn root_decls(&self) -> impl Iterator<Item = (&str, &RustVis)> {
        self.decls
            .keys()
            .filter_map(|name| Some((name.as_str(), &self.root_decl(name)?.vis)))
    }

    pub(super) fn root_decl_vis(&self, file: &str, name: &str) -> Option<&RustVis> {
        if self.known {
            self.root_decl(name).map(|decl| &decl.vis)
        } else {
            self.item_vis
                .get(&format!("{file}::{name}"))?
                .iter()
                .find(|decl| decl.scope == 0)
                .map(|decl| &decl.vis)
        }
    }

    pub(super) fn is_module_scope_at(&self, pos: usize) -> bool {
        let scope = self.scope_at(pos);
        self.scopes[scope].module
    }

    pub(super) fn is_root_scope_at(&self, pos: usize) -> bool {
        self.scope_at(pos) == 0
    }

    /// Inline-module path from the file root down to the innermost enclosing module
    /// containing `scope` (`[]` at file root).
    pub(super) fn module_chain_of(&self, scope: usize) -> Vec<String> {
        let mut chain = Vec::new();
        let mut cur = self.module_of(scope);
        while cur > 0 {
            if self.scopes[cur].module && !self.scopes[cur].name.is_empty() {
                chain.push(self.scopes[cur].name.clone());
            }
            match self.scopes[cur].parent {
                Some(parent) => cur = self.module_of(parent),
                None => break,
            }
        }
        chain.reverse();
        chain
    }

    pub(super) fn inline_chain_at(&self, pos: usize) -> Vec<String> {
        self.module_chain_of(self.scope_at(pos))
    }

    pub(super) fn inline_module_chains(&self) -> Vec<Vec<String>> {
        (1..self.scopes.len())
            .filter(|&i| self.scopes[i].module && !self.scopes[i].name.is_empty())
            .map(|i| self.module_chain_of(i))
            .collect()
    }

    pub(super) fn item_decls(&self, target_symbol: &str) -> Option<&[RustDecl]> {
        self.item_vis.get(target_symbol).map(Vec::as_slice)
    }

    pub(super) fn absorbed_super_at(&self, pos: usize) -> usize {
        self.absorbed_super_sites
            .binary_search_by_key(&pos, |(at, _)| *at)
            .map_or(0, |idx| self.absorbed_super_sites[idx].1)
    }

    /// Whether `name` is declared or imported by name in the same scope as
    /// `pos`. Either shadows a glob written there.
    pub(super) fn shadows_glob_at(&self, name: &str, pos: usize) -> bool {
        let scope = self.scope_at(pos);
        self.decls
            .get(name)
            .is_some_and(|decls| decls.iter().any(|d| d.scope == scope))
            || self
                .named
                .get(name)
                .is_some_and(|named| named.iter().any(|n| n.scope == scope))
    }

    /// Whether a module `level` reaches, through `use super::*`, a scope that
    /// holds a macro invocation which may emit the name.
    fn super_levels_hold_macro(&self, level: usize, depth: usize) -> bool {
        if depth >= 8 {
            return true;
        }
        self.globs
            .iter()
            .filter(|g| g.scope == level)
            .filter_map(|g| g.in_file_supers)
            .filter_map(|n| self.climb(level, n))
            .any(|target| {
                self.macro_scopes.contains(&target)
                    || self.super_levels_hold_macro(target, depth + 1)
            })
    }

    /// Whether the glob import that starts at `at` is the one of a block that
    /// sits in the file's own module: the only globs whose source module
    /// [`Resolver::compute_rust_glob_names`] can name.
    pub(super) fn is_root_block_glob(&self, at: usize) -> bool {
        let scope = self.scope_at(at);
        !self.scopes[scope].module && self.module_of(scope) == 0
    }

    /// When `pos`'s non-module block chain holds no macro invocation and exactly
    /// one cross-file glob import, return that glob's module specifier.
    pub(super) fn sole_block_glob_specifier_if_unmacroed(&self, pos: usize) -> Option<&str> {
        if !self.known {
            return None;
        }
        let mut level = self.scope_at(pos);
        let mut found: Option<&str> = None;
        loop {
            if self.macro_scopes.contains(&level)
                || (self.scopes[level].module && self.super_levels_hold_macro(level, 0))
            {
                return None;
            }
            if !self.scopes[level].module {
                for g in self.globs.iter().filter(|g| g.scope == level) {
                    if g.in_file_supers.is_some() || found.is_some() {
                        return None;
                    }
                    found = Some(g.specifier.as_str());
                }
            }
            if self.scopes[level].module {
                break;
            }
            level = self.scopes[level].parent?;
        }
        found
    }

    /// Whether `at` starts a glob import that names another file.
    pub(super) fn has_cross_file_glob_at(&self, at: usize) -> bool {
        self.globs
            .iter()
            .any(|g| g.at == at && g.in_file_supers.is_none())
    }

    /// See the field.
    pub(super) fn root_macro_statics(&self) -> &BTreeSet<String> {
        &self.root_macro_statics
    }

    pub(super) fn exports(&self) -> &BTreeSet<String> {
        &self.exports
    }

    /// Every glob import of the file as written, whatever scope it is in.
    pub(super) fn glob_specifiers(&self) -> impl Iterator<Item = &str> {
        self.globs.iter().map(|glob| glob.specifier.as_str())
    }

    pub(super) fn imported_names(&self) -> impl Iterator<Item = &String> {
        self.named.keys()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ExplicitArm<'a> {
    Own {
        decl_scope: usize,
        cfg_gated: bool,
    },
    Named {
        at: usize,
        local: &'a str,
        imported: &'a str,
        in_file_target: Option<usize>,
        specifier: &'a str,
        target: Option<(&'a str, &'a str)>,
        cfg_gated: bool,
    },
    Mod,
}

impl<'a> ExplicitArm<'a> {
    fn cfg_gated(&self) -> bool {
        match self {
            ExplicitArm::Own { cfg_gated, .. } | ExplicitArm::Named { cfg_gated, .. } => *cfg_gated,
            ExplicitArm::Mod => false,
        }
    }

    fn same_binding(&self, other: &Self) -> bool {
        match (self, other) {
            (ExplicitArm::Own { decl_scope: a, .. }, ExplicitArm::Own { decl_scope: b, .. }) => {
                a == b
            }
            (ExplicitArm::Mod, ExplicitArm::Mod) => true,
            (
                ExplicitArm::Named {
                    imported: ia,
                    in_file_target: fa,
                    target: ta,
                    specifier: sa,
                    ..
                },
                ExplicitArm::Named {
                    imported: ib,
                    in_file_target: fb,
                    target: tb,
                    specifier: sb,
                    ..
                },
            ) => {
                if ta.is_some() || tb.is_some() {
                    ta == tb
                } else if fa.is_some() || fb.is_some() {
                    fa == fb && ia == ib
                } else {
                    sa == sb && ia == ib
                }
            }
            _ => false,
        }
    }
}

enum ExplicitOutcome<'a> {
    Arm(ExplicitArm<'a>),
    Blocked,
    Abstain(&'static str),
}

#[derive(Default)]
struct OriginWalk<'a> {
    /// `(file, scope_id, name)` of nodes entered past depth 2, allocated lazily
    /// only for multi-hop walks to break cycles.
    seen: Option<BTreeSet<(&'a str, usize, &'a str)>>,
    found: BTreeSet<(String, String)>,
    abstain: Option<&'static str>,
    shadows: bool,
}

impl Resolver {
    const RUST_ORIGIN_MAX_DEPTH: usize = 8;

    /// Collect all declarations, named imports, and `mod` declarations for
    /// `name` directly in `level`, applying `R-cfg` across multiple arms.
    fn rust_explicit_in<'a>(
        &'a self,
        file: &str,
        scope: &'a RustFileScope,
        level: usize,
        name: &'a str,
        depth: usize,
    ) -> Option<ExplicitOutcome<'a>> {
        let mut arms: Vec<ExplicitArm<'a>> = Vec::new();
        if let Some(decls) = scope.decls.get(name) {
            for decl in decls.iter().filter(|d| d.scope == level) {
                arms.push(ExplicitArm::Own {
                    decl_scope: decl.scope,
                    cfg_gated: decl.cfg_gated,
                });
            }
        }
        if let Some(named) = scope.named.get(name) {
            for import in named.iter().filter(|n| n.scope == level) {
                let target = self
                    .rust_import_targets
                    .get(&(file.to_string(), import.at, name.to_string()))
                    .map(|(f, n)| (f.as_str(), n.as_str()));
                arms.push(ExplicitArm::Named {
                    at: import.at,
                    local: name,
                    imported: import.imported.as_str(),
                    in_file_target: import.in_file_target,
                    specifier: import.specifier.as_str(),
                    target,
                    cfg_gated: import.cfg_gated && !scope.gate_covers_scope(import, level),
                });
            }
        }
        if !arms.is_empty() {
            let first = &arms[0];
            let agree = arms.iter().all(|arm| arm.same_binding(first));
            let gated_count = arms.iter().filter(|arm| arm.cfg_gated()).count();
            let has_globs_here = scope
                .globs
                .iter()
                .any(|g| g.scope == level && g.in_file_supers.is_none());
            return Some(if agree {
                if gated_count == arms.len() {
                    if has_globs_here && matches!(first, ExplicitArm::Named { .. }) {
                        ExplicitOutcome::Abstain("rust_cfg_gated_import_beside_glob")
                    } else if matches!(
                        first,
                        ExplicitArm::Named {
                            in_file_target: Some(_),
                            ..
                        }
                    ) {
                        ExplicitOutcome::Blocked
                    } else {
                        ExplicitOutcome::Arm(first.clone())
                    }
                } else {
                    ExplicitOutcome::Arm(first.clone())
                }
            } else if gated_count == arms.len() {
                ExplicitOutcome::Abstain("rust_cfg_variant_import")
            } else if gated_count > 0 {
                ExplicitOutcome::Abstain("rust_cfg_gated_import_beside_ungated")
            } else {
                ExplicitOutcome::Blocked
            });
        }
        if scope
            .mod_decls
            .get(name)
            .is_some_and(|scopes| scopes.contains(&level))
        {
            return Some(ExplicitOutcome::Arm(ExplicitArm::Mod));
        }
        // A module that writes `use super::*;` has its parent's names.
        if scope.scopes[level].module && depth < 8 {
            for glob in scope.globs.iter().filter(|g| g.scope == level) {
                if let Some(n) = glob.in_file_supers {
                    if let Some(target) = scope.climb(level, n) {
                        if let Some(found) =
                            self.rust_explicit_in(file, scope, target, name, depth + 1)
                        {
                            return Some(found);
                        }
                    }
                }
            }
        }
        None
    }

    fn arm_to_lookup(&self, scope: &RustFileScope, arm: ExplicitArm<'_>) -> Lookup {
        match arm {
            ExplicitArm::Own { decl_scope, .. } => Lookup {
                origin: RustOrigin::Own,
                import_at: None,
                glob_at: None,
                abstain: None,
                own_scope: Some(decl_scope),
            },
            ExplicitArm::Mod => Lookup {
                origin: RustOrigin::Mod,
                import_at: None,
                glob_at: None,
                abstain: None,
                own_scope: None,
            },
            ExplicitArm::Named {
                at,
                local,
                imported,
                in_file_target,
                ..
            } => {
                let in_file = in_file_target.is_some_and(|target| {
                    imported == local
                        && scope
                            .decls
                            .get(imported)
                            .is_some_and(|decls| decls.iter().any(|d| d.scope == target))
                });
                if in_file {
                    Lookup {
                        origin: RustOrigin::Own,
                        import_at: None,
                        glob_at: None,
                        abstain: None,
                        own_scope: in_file_target,
                    }
                } else {
                    Lookup {
                        origin: RustOrigin::Named,
                        import_at: Some((at, local.to_string())),
                        glob_at: None,
                        abstain: None,
                        own_scope: None,
                    }
                }
            }
        }
    }

    /// The lookup of `name` at `scope_id` in `file`, with `R-cfg` checks and
    /// what the index can prove of the glob imports in scope. `None` for a file
    /// this resolver holds no Rust scope for.
    fn rust_lookup_at_scope(&self, file: &str, name: &str, mut level: usize) -> Option<Lookup> {
        let scope = self.rust_site_scope.get(file)?;
        let unknown = |abstain: Option<&'static str>| Lookup {
            origin: RustOrigin::Unknown,
            import_at: None,
            glob_at: None,
            abstain,
            own_scope: None,
        };
        if !scope.known {
            return Some(unknown(None));
        }
        let glob_answer = |at: usize| match self.rust_glob_names.get(&(file.to_string(), at)) {
            None => GlobAnswer::Unknown,
            Some(provided) => match provided.get(name) {
                None => GlobAnswer::Irrelevant,
                Some(Some(_)) => GlobAnswer::Provides,
                Some(None) => GlobAnswer::Unknown,
            },
        };
        let mut glob_in_module = false;
        loop {
            // (a) A declaration or a named import answers (subject to R-cfg).
            if let Some(outcome) = self.rust_explicit_in(file, scope, level, name, 0) {
                match outcome {
                    ExplicitOutcome::Arm(arm) => {
                        if arm.cfg_gated() && !scope.scopes[level].module {
                            if let Some(outer_abstain) =
                                self.rust_outer_cfg_conflict(file, scope, level, name, &arm)
                            {
                                return Some(unknown(Some(outer_abstain)));
                            }
                        }
                        return Some(self.arm_to_lookup(scope, arm));
                    }
                    ExplicitOutcome::Blocked => return Some(unknown(None)),
                    ExplicitOutcome::Abstain(reason) => return Some(unknown(Some(reason))),
                }
            }
            // (c) A macro that may emit the name leaves it unanswered here.
            if scope.macro_scopes.contains(&level)
                || (scope.scopes[level].module && scope.super_levels_hold_macro(level, 0))
            {
                return Some(unknown(None));
            }
            // (b) A glob that may provide it does too.
            let module = scope.scopes[level].module;
            let mut unproven = false;
            let mut provides: Vec<usize> = Vec::new();
            for g in scope.globs.iter().filter(|g| g.scope == level) {
                match g.in_file_supers {
                    Some(n) => {
                        unproven |= !module;
                        if module {
                            if let Some(target) = scope.climb(level, n) {
                                for tg in scope.globs.iter().filter(|tg| tg.scope == target) {
                                    if tg.in_file_supers.is_some() {
                                        glob_in_module = true;
                                    } else {
                                        match glob_answer(tg.at) {
                                            GlobAnswer::Irrelevant => {}
                                            GlobAnswer::Provides | GlobAnswer::Unknown => {
                                                glob_in_module = true;
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    None => match glob_answer(g.at) {
                        GlobAnswer::Irrelevant => {}
                        GlobAnswer::Provides => provides.push(g.at),
                        GlobAnswer::Unknown => unproven = true,
                    },
                }
            }
            if !module {
                if unproven || provides.len() > 1 {
                    return Some(unknown(None));
                }
                if let Some(&at) = provides.first() {
                    return Some(Lookup {
                        origin: RustOrigin::Glob,
                        import_at: None,
                        glob_at: Some(at),
                        abstain: None,
                        own_scope: None,
                    });
                }
            } else if unproven || !provides.is_empty() {
                glob_in_module = true;
            }
            // (d) Outward, up to the module boundary.
            if module {
                break;
            }
            match scope.scopes[level].parent {
                Some(parent) => level = parent,
                None => break,
            }
        }
        Some(Lookup {
            origin: if glob_in_module {
                RustOrigin::Glob
            } else {
                RustOrigin::Absent
            },
            import_at: None,
            glob_at: None,
            abstain: None,
            own_scope: None,
        })
    }

    /// The lookup of `name` at `pos` in `file`, with what the index can prove of the
    /// glob imports in scope. `None` for a file this resolver
    /// holds no Rust scope for.
    fn rust_lookup(&self, file: &str, name: &str, pos: usize) -> Option<Lookup> {
        let scope = self.rust_site_scope.get(file)?;
        let level = scope.scope_at(pos);
        self.rust_lookup_at_scope(file, name, level)
    }

    /// Where the bare `name`, written at `site` in `file`, comes from. `None`
    /// for a file this resolver holds no Rust scope for.
    pub(super) fn rust_origin_at(&self, file: &str, name: &str, site: Site) -> Option<RustOrigin> {
        Some(self.rust_lookup(file, name, site.pos)?.origin)
    }

    /// The `(file, declared name)` the explicit import that answers `name` at
    /// `site` binds, when the answer is a named import.
    pub(super) fn rust_named_binding_at(
        &self,
        file: &str,
        name: &str,
        site: Site,
    ) -> Option<&(String, String)> {
        let lookup = self.rust_lookup(file, name, site.pos)?;
        if lookup.origin != RustOrigin::Named {
            return None;
        }
        let (at, local) = lookup.import_at?;
        self.rust_import_targets.get(&(file.to_string(), at, local))
    }

    /// The `(file, declared name)` an import binds `name` to where it is read at
    /// `site`: Rust asks its scopes - an explicit `use` answers with its own
    /// target, a glob or an unbound name with the file-wide table - and every
    /// other family asks [`Self::import_binding_at`].
    pub(super) fn import_binding_for_site(
        &self,
        family: super::LangFamily,
        file: &str,
        scope: Option<&str>,
        name: &str,
        site: Site,
    ) -> Option<&(String, String)> {
        if family != super::LangFamily::Rust {
            return self.import_binding_at(family, file, scope, name);
        }
        let lookup = self.rust_lookup(file, name, site.pos)?;
        match lookup.origin {
            RustOrigin::Named => self.rust_named_binding_at(file, name, site),
            // A block glob the index proved to provide the name binds it to its
            // own declaration; any other glob is told by the file-wide table.
            RustOrigin::Glob if lookup.glob_at.is_some() => self
                .rust_glob_names
                .get(&(file.to_string(), lookup.glob_at?))?
                .get(name)?
                .as_ref(),
            RustOrigin::Glob | RustOrigin::Mod => self.import_bindings.get(file)?.get(name),
            RustOrigin::Absent | RustOrigin::Own | RustOrigin::Unknown => None,
        }
    }

    fn rust_sole_block_glob_provides(
        &self,
        file: &str,
        name: &str,
        target_file: &str,
        site: Site,
    ) -> bool {
        if target_file == file {
            return false;
        }
        let Some(spec) = self
            .rust_site_scope
            .get(file)
            .and_then(|scope| scope.sole_block_glob_specifier_if_unmacroed(site.pos))
        else {
            return false;
        };
        self.resolve_import_path(file, "rust", spec)
            .map(ResolvedImportTarget::into_path)
            .as_deref()
            == Some(target_file)
            && self
                .rust_site_scope
                .get(target_file)
                .filter(|s| s.is_known())
                .and_then(|s| s.root_decl(name))
                .is_some_and(|decl| self.rust_decl_is_visible_to(file, target_file, &decl.vis))
    }

    /// Whether any in-repo glob import visible at `site` in `file` resolves to
    /// `target_file` (directly, via an in-file `use super::*` when
    /// `target_file == file`, or transitively through `rust_module_globs` /
    /// same-crate `rust_scope_globs`).
    fn rust_glob_in_scope_reaches(&self, file: &str, target_file: &str, site: Site) -> bool {
        let Some(scope) = self.rust_site_scope.get(file).filter(|s| s.is_known()) else {
            return false;
        };
        let at = scope.scope_at(site.pos);
        if target_file == file && scope.has_in_file_super_glob(at) {
            return true;
        }
        let mut queue: std::collections::VecDeque<String> = std::collections::VecDeque::new();
        let mut visited: BTreeSet<String> = BTreeSet::new();
        for spec in scope.visible_globs(at) {
            if let Some(resolved) = self
                .resolve_import_path(file, "rust", spec)
                .map(ResolvedImportTarget::into_path)
            {
                if resolved == target_file {
                    return true;
                }
                if visited.insert(resolved.clone()) {
                    queue.push_back(resolved);
                }
            } else {
                // Uniform-path `#[path = "..."] mod m; use m::*;` globs may not
                // match `resolve_import_path`'s filesystem fallback; ask the
                // module graph directly.
                let parts: Vec<&str> = spec.split("::").filter(|s| !s.is_empty()).collect();
                if !parts.is_empty() {
                    for (resolved, inline) in
                        self.rust_module_graph.resolve_rel_path(file, 0, &parts)
                    {
                        if inline.is_empty() {
                            if resolved == target_file {
                                return true;
                            }
                            if visited.insert(resolved.clone()) {
                                queue.push_back(resolved);
                            }
                        }
                    }
                }
            }
        }
        let mut hops = 0usize;
        while let Some(current) = queue.pop_front() {
            hops += 1;
            if hops > 32 {
                break;
            }
            for next in self.rust_module_globs.get(&current).into_iter().flatten() {
                if next == target_file {
                    return true;
                }
                if visited.insert(next.clone()) {
                    queue.push_back(next.clone());
                }
            }
            if self
                .rust_module_graph
                .shares_crate_or_unowned(file, &current)
            {
                for next in self.rust_scope_globs.get(&current).into_iter().flatten() {
                    if next == target_file {
                        return true;
                    }
                    if visited.insert(next.clone()) {
                        queue.push_back(next.clone());
                    }
                }
            }
        }
        false
    }

    /// Whether the corpus-unique rung must not bind a bare Rust reference to a
    /// declaration of `target_file`: the origin of the name is `Absent` (proven
    /// not in scope), `Glob` with no in-repo glob import in scope resolving to
    /// `target_file`, or `Unknown` here (unknown macro in scope, missing
    /// `rust_scope_facts`, or unprovable block glob), so a `>= 0.9`
    /// `UniqueGlobal` guess must abstain unless the origin is `Unknown` and
    /// `target_file` itself is directly glob-imported in an unmacroed sole
    /// block glob and plainly declares the visible item (`rs.s35c`).
    pub(super) fn rust_unique_rung_declines(
        &self,
        family: super::LangFamily,
        file: &str,
        name: &str,
        target_file: &str,
        site: Site,
    ) -> bool {
        if family != super::LangFamily::Rust {
            return false;
        }
        match self.rust_origin_at(file, name, site) {
            Some(RustOrigin::Absent) => true,
            Some(RustOrigin::Glob) => !self.rust_glob_in_scope_reaches(file, target_file, site),
            Some(RustOrigin::Unknown) => {
                !self.rust_sole_block_glob_provides(file, name, target_file, site)
            }
            _ => false,
        }
    }

    /// Whether the corpus-unique rung must not bind a bare Rust call to a
    /// declaration of `target_file`: declines `Absent` (proven not in scope,
    /// except when the caller file is an unowned `include!` fragment), `Glob`
    /// with no in-repo glob import in scope resolving to `target_file`, and
    /// `Unknown` (subject to the `rs.s35c` sole-block-glob exception).
    pub(super) fn rust_call_unique_rung_declines(
        &self,
        family: super::LangFamily,
        file: &str,
        name: &str,
        target_file: &str,
        site: Site,
    ) -> bool {
        if family != super::LangFamily::Rust {
            return false;
        }
        match self.rust_origin_at(file, name, site) {
            Some(RustOrigin::Absent) => {
                !(self.rust_module_graph.is_unowned(file)
                    || self.rust_module_graph.is_unowned(target_file))
            }
            Some(RustOrigin::Glob) => !self.rust_glob_in_scope_reaches(file, target_file, site),
            Some(RustOrigin::Unknown) => {
                !self.rust_sole_block_glob_provides(file, name, target_file, site)
            }
            _ => false,
        }
    }

    /// Whether the corpus-unique rung must not bind a bare Rust type or
    /// heritage reference to a declaration of `target_file`: declines both
    /// `RustOrigin::Absent` (proved not in scope at this site) and
    /// `RustOrigin::Unknown` (unless `rust_unique_rung_declines` admits the
    /// sole unmacroed block glob).
    pub(super) fn rust_type_unique_rung_declines(
        &self,
        file: &str,
        name: &str,
        target_file: &str,
        site: Site,
    ) -> bool {
        if self.rust_origin_at(file, name, site) == Some(RustOrigin::Absent) {
            return true;
        }
        self.rust_unique_rung_declines(super::LangFamily::Rust, file, name, target_file, site)
    }

    /// Whether the import rung must stand aside for a bare Rust call: a
    /// declaration in scope shadows a glob, and a name whose binding cannot be
    /// told apart is declined rather than guessed. Every other family answers
    /// `false`.
    pub(super) fn rust_import_rung_declines(
        &self,
        family: super::LangFamily,
        file: &str,
        name: &str,
        site: Site,
    ) -> bool {
        family == super::LangFamily::Rust
            && matches!(
                self.rust_origin_at(file, name, site),
                Some(RustOrigin::Own | RustOrigin::Unknown)
            )
    }

    /// Whether the same-file rung must stand aside for a bare Rust call: it may
    /// bind only a declaration that is in scope at the site, so a name an import
    /// brings in, or one declared in a scope the site cannot see, is not its to
    /// answer. Every other family answers `false`.
    pub(super) fn rust_same_file_rung_declines(
        &self,
        family: super::LangFamily,
        file: &str,
        name: &str,
        site: Site,
    ) -> bool {
        family == super::LangFamily::Rust
            && self
                .rust_origin_at(file, name, site)
                .is_some_and(|origin| origin != RustOrigin::Own)
    }

    /// The identity of the declaration of this file that answers the bare
    /// `name` at `site`, for a name the file declares under more than one
    /// identity outside a type (`fn scratch()` in two inline test modules).
    ///
    /// The symbol table files every such declaration under the file's own
    /// namespace and cannot choose; the scope walk can, because it stops at the
    /// one scope whose declaration (or whose `use` of a declaration in this
    /// file) is in scope at the site. `None` for a name with one identity (the
    /// lexical walk has it), for an origin that is not this file, and where two
    /// identities share the answering scope.
    pub(super) fn rust_own_identity_at(
        &self,
        file: &str,
        name: &str,
        site: Site,
    ) -> Option<String> {
        let scope = self.rust_site_scope.get(file)?;
        let declared = scope.namesakes.get(name)?;
        let lookup = self.rust_lookup(file, name, site.pos)?;
        if lookup.origin != RustOrigin::Own {
            return None;
        }
        let answering = lookup.own_scope?;
        let mut identities = declared
            .iter()
            .filter(|(at, _)| *at == answering)
            .map(|(_, identity)| identity);
        let first = identities.next()?;
        identities
            .all(|other| other == first)
            .then(|| first.clone())
    }

    /// Three-valued visibility check: can `caller_file` at `caller_site` name `target_symbol`
    /// declared in `target_file`?
    pub(super) fn rust_item_visible_at(
        &self,
        family: LangFamily,
        caller_file: &str,
        caller_site: Site,
        target_file: &str,
        target_symbol: &str,
    ) -> RustVisResult {
        if family != LangFamily::Rust {
            return RustVisResult::Visible;
        }
        let Some(target_scope) = self.rust_site_scope.get(target_file) else {
            return RustVisResult::Visible;
        };
        let Some(decls) = target_scope.item_decls(target_symbol) else {
            return RustVisResult::Visible;
        };
        if decls.is_empty() {
            return RustVisResult::Visible;
        }
        let caller_inline = self
            .rust_site_scope
            .get(caller_file)
            .map(|s| s.inline_chain_at(caller_site.pos))
            .unwrap_or_default();
        let mut last_hidden: Option<RustVisResult> = None;
        for decl in decls {
            let target_inline = target_scope.module_chain_of(decl.scope);
            match self.rust_module_graph.check_vis(
                caller_file,
                &caller_inline,
                target_file,
                &target_inline,
                &decl.vis,
                target_symbol,
            ) {
                RustVisResult::Visible => return RustVisResult::Visible,
                hidden @ RustVisResult::Hidden { .. } => last_hidden = Some(hidden),
            }
        }
        last_hidden.unwrap_or(RustVisResult::Visible)
    }

    /// Module-path value reference visibility check (allows unannotated `Private`
    /// items referenced explicitly by path such as macro handler tables, while
    /// enforcing explicit `pub(...)` visibilities).
    pub(super) fn rust_path_value_ref_visible_at(
        &self,
        family: LangFamily,
        caller_file: &str,
        caller_site: Site,
        target_file: &str,
        target_symbol: &str,
    ) -> RustVisResult {
        if let Some(target_scope) = self.rust_site_scope.get(target_file) {
            if let Some(decls) = target_scope.item_decls(target_symbol) {
                if !decls.is_empty() && decls.iter().all(|d| d.vis == RustVis::Private) {
                    return RustVisResult::Visible;
                }
            }
        }
        self.rust_item_visible_at(family, caller_file, caller_site, target_file, target_symbol)
    }

    /// Checks visibility of both a type member (`Type.method`) and its declaring type
    /// (`Type`) when present in `target_file`.
    pub(super) fn rust_type_and_member_visible_at(
        &self,
        family: LangFamily,
        caller_file: &str,
        caller_site: Site,
        target_file: &str,
        type_name: &str,
        member_symbol: &str,
    ) -> RustVisResult {
        if family != LangFamily::Rust {
            return RustVisResult::Visible;
        }
        let type_symbol = self.qualified_for(target_file, type_name);
        if let hidden @ RustVisResult::Hidden { .. } =
            self.rust_item_visible_at(family, caller_file, caller_site, target_file, &type_symbol)
        {
            return hidden;
        }
        self.rust_item_visible_at(family, caller_file, caller_site, target_file, member_symbol)
    }

    /// Check visibility of a resolved Rust type `(home_file, home_type)` and
    /// its resolved method `(target_file, target_symbol)` separately, so cross-
    /// file `impl`s and renamed type aliases (`use a::Hidden as Alias`) check
    /// the real declaring file and symbol.
    pub(super) fn rust_home_and_member_visible_at(
        &self,
        caller_file: &str,
        caller_site: Site,
        home_file: &str,
        home_type: &str,
        target_file: &str,
        target_symbol: &str,
    ) -> RustVisResult {
        let type_symbol = self.qualified_for(home_file, home_type);
        if let hidden @ RustVisResult::Hidden { .. } = self.rust_item_visible_at(
            LangFamily::Rust,
            caller_file,
            caller_site,
            home_file,
            &type_symbol,
        ) {
            return hidden;
        }
        self.rust_item_visible_at(
            LangFamily::Rust,
            caller_file,
            caller_site,
            target_file,
            target_symbol,
        )
    }

    /// Whether a file-root item with visibility `vis` in `declarer` is visible to
    /// `importer` (at file root, e.g. for `use declarer::*;` or `pub use declarer::*;`).
    pub(super) fn rust_decl_is_visible_to(
        &self,
        importer: &str,
        declarer: &str,
        vis: &RustVis,
    ) -> bool {
        self.rust_module_graph
            .check_vis(importer, &[], declarer, &[], vis, declarer)
            == RustVisResult::Visible
    }

    /// When a block-level `#[cfg]` binding is reached, check whether any outer
    /// scope up to the enclosing module binds `name` differently or globs.
    fn rust_outer_cfg_conflict<'a>(
        &'a self,
        file: &str,
        scope: &'a RustFileScope,
        mut level: usize,
        name: &'a str,
        inner_arm: &ExplicitArm<'a>,
    ) -> Option<&'static str> {
        while !scope.scopes[level].module {
            let Some(parent) = scope.scopes[level].parent else {
                break;
            };
            level = parent;
            if let Some(outcome) = self.rust_explicit_in(file, scope, level, name, 0) {
                return match outcome {
                    ExplicitOutcome::Arm(outer_arm) if outer_arm.same_binding(inner_arm) => None,
                    ExplicitOutcome::Arm(_) | ExplicitOutcome::Blocked => {
                        Some("rust_cfg_gated_import_beside_ungated")
                    }
                    ExplicitOutcome::Abstain(reason) => Some(reason),
                };
            }
            if scope.globs.iter().any(|g| g.scope == level) {
                return Some("rust_cfg_gated_import_beside_glob");
            }
        }
        None
    }

    /// Check whether `name` at `scope_id` in `file` is declared or imported
    /// only in some OTHER scope of `file` (`R-use-scope b` / `R-inline` guard
    /// for rung `2d`).
    pub(super) fn rust_bound_only_in_other_scopes(
        &self,
        file: &str,
        scope_id: usize,
        name: &str,
    ) -> bool {
        if self.rust_interim_files.contains_key(file) {
            return false;
        }
        let Some(scope) = self.rust_site_scope.get(file).filter(|s| s.known) else {
            return false;
        };
        if scope.scopes.len() <= 1 {
            return false;
        }
        let Some(lookup) = self.rust_lookup_at_scope(file, name, scope_id) else {
            return false;
        };
        if lookup.abstain.is_some() || matches!(lookup.origin, RustOrigin::Own | RustOrigin::Named)
        {
            return false;
        }
        scope.has_decl_named(name) || scope.has_named_import(name)
    }

    pub(super) fn rust_symbol_in_scope(
        &self,
        file: &str,
        scope_id: usize,
        name: &str,
    ) -> Option<(String, SymbolKind)> {
        let scope = self.rust_site_scope.get(file)?;
        for (path, kind, family, identity) in self.symbol_index.get(name)? {
            if path != file || *family != LangFamily::Rust {
                continue;
            }
            if scope
                .item_decls(identity)
                .is_some_and(|decls| decls.iter().any(|d| d.scope_id() == scope_id))
            {
                return Some((identity.to_string(), *kind));
            }
        }
        None
    }

    pub(super) fn rust_symbol_kind_at(
        &self,
        file: &str,
        name: &str,
        decl_scope: usize,
    ) -> Option<SymbolKind> {
        let scope = self.rust_site_scope.get(file)?;
        if decl_scope == 0 || scope.scopes[decl_scope].module {
            return self.symbol_kind_in(file, name);
        }
        let qual = self.qualified_for(file, name);
        self.symbol_index
            .get(&qual)
            .into_iter()
            .flatten()
            .find(|(path, _, family, _)| path == file && *family == LangFamily::Rust)
            .map(|(_, kind, _, _)| *kind)
            .or_else(|| self.symbol_kind_in(file, name))
    }

    pub(super) fn rust_item_origin(
        &self,
        file: &str,
        scope_id: usize,
        name: &str,
        accept: &dyn Fn(SymbolKind) -> bool,
    ) -> RustOriginOutcome {
        let mut walk = OriginWalk::default();
        self.rust_origin_walk(file, scope_id, name, accept, 0, &mut walk);
        if let Some(reason) = walk.abstain {
            RustOriginOutcome::Abstain(reason)
        } else if walk.shadows {
            RustOriginOutcome::Unknown
        } else if walk.found.len() == 1 {
            walk.found
                .into_iter()
                .next()
                .map_or(RustOriginOutcome::Unknown, RustOriginOutcome::One)
        } else {
            RustOriginOutcome::Unknown
        }
    }

    pub(super) fn rust_type_origin(
        &self,
        file: &str,
        scope_id: usize,
        name: &str,
    ) -> RustOriginOutcome {
        self.rust_item_origin(file, scope_id, name, &Self::rust_type_kind)
    }

    /// Resolve a Rust type spelling — bare (`Client`) or qualified
    /// (`crate_a::Client`, `mod_a::sub::Client`, `self::Client`) — to its
    /// declaring `(file, symbol)` home using `file`'s `use` and module scope.
    pub(super) fn rust_resolve_type_path_origin(
        &self,
        file: &str,
        site_pos: usize,
        site_scope_id: usize,
        type_path: &str,
    ) -> RustOriginOutcome {
        if let Some((mod_path, tail)) = type_path.rsplit_once("::") {
            if mod_path == "self" {
                return self.rust_type_origin(file, site_scope_id, tail);
            }
            if let Some(Ok((target_mod_file, inline_chain))) =
                self.rust_exact_module_target_from(file, Site::of(site_pos), mod_path)
            {
                if let Some(target_scope_id) = self
                    .rust_site_scope
                    .get(&target_mod_file)
                    .and_then(|s| s.module_scope_for_chain(&inline_chain))
                {
                    return self.rust_type_origin(&target_mod_file, target_scope_id, tail);
                }
            }
            return RustOriginOutcome::Unknown;
        }
        self.rust_type_origin(file, site_scope_id, type_path)
    }

    /// Resolve a multi-hit Rust method on `type_path` (bare or qualified) at
    /// `file` / `scope` via `rust_resolve_type_path_origin` + `rust_pick_method`.
    pub(super) fn rust_pick_method_for_type_path(
        &self,
        file: &str,
        scope: Option<&str>,
        type_path: &str,
        method: &str,
        hits: &[(String, String)],
    ) -> Option<(String, String)> {
        if self.rust_interim_files.contains_key(file) {
            return None;
        }
        let site_scope = self.rust_site_scope.get(file).filter(|s| s.is_known())?;
        let module_path = scope
            .and_then(|s| s.rsplit_once("::").map(|(m, _)| m))
            .unwrap_or("");
        let scope_id = site_scope
            .module_scope_for_path_str(module_path)
            .unwrap_or(0);
        let site_pos = site_scope.scopes.get(scope_id).map_or(0, |s| s.start);
        let home = self
            .rust_resolve_type_path_origin(file, site_pos, scope_id, type_path)
            .one()?;
        match self.rust_pick_method(&home, hits, method, file, scope_id) {
            RustPick::One(picked) => Some(picked),
            RustPick::None | RustPick::Abstain(_) => None,
        }
    }

    /// A named Rust import whose module declares nothing by that name: follow the
    /// barrel's `use` / re-export items (`pub use a::name;`, `pub(crate) use b::*;`).
    pub(super) fn rust_import_through_barrel(
        &self,
        caller: &str,
        module_file: &str,
        name: &str,
    ) -> Option<(String, String)> {
        if caller == module_file {
            return self.rust_item_origin(module_file, 0, name, &|_| true).one();
        }
        let scope = self.rust_site_scope.get(module_file).filter(|s| s.known)?;
        if !scope.exports.contains(name) {
            return None;
        }
        let Some(ExplicitOutcome::Arm(arm @ ExplicitArm::Named { .. })) =
            self.rust_explicit_in(module_file, scope, 0, name, 0)
        else {
            return None;
        };
        let mut walk = OriginWalk::default();
        self.rust_walk_explicit_arm(
            mod_file_ref(self, module_file),
            &arm,
            name,
            &|_| true,
            0,
            &mut walk,
        );
        if walk.abstain.is_none() && !walk.shadows && walk.found.len() == 1 {
            walk.found.into_iter().next()
        } else {
            None
        }
    }

    fn rust_origin_walk<'a>(
        &'a self,
        file: &'a str,
        mut level: usize,
        name: &'a str,
        accept: &dyn Fn(SymbolKind) -> bool,
        depth: usize,
        walk: &mut OriginWalk<'a>,
    ) {
        if let Some(reason) = self.rust_interim_files.get(file) {
            walk.abstain.get_or_insert(reason);
            return;
        }
        if depth > Self::RUST_ORIGIN_MAX_DEPTH || walk.found.len() > 1 || walk.abstain.is_some() {
            return;
        }
        if depth >= 2
            && !walk
                .seen
                .get_or_insert_with(BTreeSet::new)
                .insert((file, level, name))
        {
            return;
        }
        let Some(scope) = self.rust_site_scope.get(file).filter(|s| s.known) else {
            return;
        };
        if level >= scope.scopes.len() {
            return;
        }
        loop {
            if let Some(outcome) = self.rust_explicit_in(file, scope, level, name, 0) {
                match outcome {
                    ExplicitOutcome::Abstain(reason) => {
                        walk.abstain.get_or_insert(reason);
                        return;
                    }
                    ExplicitOutcome::Blocked => {
                        walk.shadows = true;
                        return;
                    }
                    ExplicitOutcome::Arm(arm) => {
                        if arm.cfg_gated() && !scope.scopes[level].module {
                            if let Some(reason) =
                                self.rust_outer_cfg_conflict(file, scope, level, name, &arm)
                            {
                                walk.abstain.get_or_insert(reason);
                                return;
                            }
                        }
                        self.rust_walk_explicit_arm(file, &arm, name, accept, depth, walk);
                        return;
                    }
                }
            }
            if scope.macro_scopes.contains(&level)
                || (scope.scopes[level].module && scope.super_levels_hold_macro(level, 0))
            {
                return;
            }
            let is_module = scope.scopes[level].module;
            let globs_here = scope.globs.iter().filter(|g| g.scope == level);
            let mut found_in_block_globs = false;
            for glob in globs_here {
                if let Some(n) = glob.in_file_supers {
                    if is_module {
                        if let Some(target) = scope.climb(level, n) {
                            self.rust_origin_walk(file, target, name, accept, depth + 1, walk);
                        }
                    } else {
                        walk.shadows = true;
                        return;
                    }
                    continue;
                }
                if !is_module {
                    match self.rust_glob_names.get(&(file.to_string(), glob.at)) {
                        None => {
                            walk.shadows = true;
                            return;
                        }
                        Some(provided) => match provided.get(name) {
                            None => {}
                            Some(Some((tf, tn))) => {
                                found_in_block_globs = true;
                                self.rust_origin_walk(
                                    tf.as_str(),
                                    0,
                                    tn.as_str(),
                                    accept,
                                    depth + 1,
                                    walk,
                                );
                            }
                            Some(None) => {
                                walk.shadows = true;
                                return;
                            }
                        },
                    }
                } else {
                    self.rust_walk_module_glob(file, glob, name, accept, depth, walk);
                }
                if walk.found.len() > 1 || walk.abstain.is_some() {
                    return;
                }
            }
            if found_in_block_globs && (!walk.found.is_empty() || walk.shadows) {
                return;
            }
            if is_module {
                break;
            }
            match scope.scopes[level].parent {
                Some(parent) => level = parent,
                None => break,
            }
        }
    }

    fn rust_walk_explicit_arm<'a>(
        &'a self,
        file: &'a str,
        arm: &ExplicitArm<'a>,
        name: &'a str,
        accept: &dyn Fn(SymbolKind) -> bool,
        depth: usize,
        walk: &mut OriginWalk<'a>,
    ) {
        match arm {
            ExplicitArm::Own { decl_scope, .. } => {
                if self
                    .rust_symbol_kind_at(file, name, *decl_scope)
                    .is_some_and(accept)
                {
                    walk.found.insert((file.to_string(), name.to_string()));
                } else {
                    walk.shadows = true;
                }
            }
            ExplicitArm::Mod => {
                walk.shadows = true;
            }
            ExplicitArm::Named {
                at,
                imported,
                in_file_target,
                specifier,
                target,
                ..
            } => {
                if let Some(target_scope) = *in_file_target {
                    self.rust_origin_walk(file, target_scope, imported, accept, depth + 1, walk);
                    return;
                }
                if let Some((tf, tn)) = *target {
                    // Check if the specifier actually lands inside an inline
                    // module of `tf` when `tf` did not declare `tn` at root.
                    if let Some(Ok((mod_file, inline_chain))) =
                        self.rust_exact_module_target_from(file, Site::of(*at), specifier)
                    {
                        if !inline_chain.is_empty() {
                            if let Some(mod_scope) = self.rust_site_scope.get(&mod_file) {
                                if let Some(target_scope) =
                                    mod_scope.module_scope_for_chain(&inline_chain)
                                {
                                    self.rust_origin_walk(
                                        mod_file_ref(self, &mod_file),
                                        target_scope,
                                        imported,
                                        accept,
                                        depth + 1,
                                        walk,
                                    );
                                    return;
                                }
                            }
                        }
                    }
                    self.rust_origin_walk(tf, 0, tn, accept, depth + 1, walk);
                    return;
                }
                if let Some(Ok((mod_file, inline_chain))) =
                    self.rust_exact_module_target_from(file, Site::of(*at), specifier)
                {
                    if let Some(mod_scope) = self.rust_site_scope.get(&mod_file) {
                        if let Some(target_scope) = mod_scope.module_scope_for_chain(&inline_chain)
                        {
                            self.rust_origin_walk(
                                mod_file_ref(self, &mod_file),
                                target_scope,
                                imported,
                                accept,
                                depth + 1,
                                walk,
                            );
                            return;
                        }
                    }
                }
                walk.shadows = true;
            }
        }
    }

    fn rust_walk_module_glob<'a>(
        &'a self,
        file: &'a str,
        glob: &GlobImport,
        name: &'a str,
        accept: &dyn Fn(SymbolKind) -> bool,
        depth: usize,
        walk: &mut OriginWalk<'a>,
    ) {
        let Some(target_file) = self
            .resolve_import_path(file, "rust", &glob.specifier)
            .map(ResolvedImportTarget::into_path)
        else {
            return;
        };
        if target_file == file {
            if let Some(Ok((mod_file, inline_chain))) =
                self.rust_exact_module_target_from(file, Site::of(glob.at), &glob.specifier)
            {
                if mod_file == file && !inline_chain.is_empty() {
                    if let Some(mod_scope) = self.rust_site_scope.get(file) {
                        if let Some(target_scope) = mod_scope.module_scope_for_chain(&inline_chain)
                        {
                            self.rust_origin_walk(
                                file,
                                target_scope,
                                name,
                                accept,
                                depth + 1,
                                walk,
                            );
                        }
                    }
                }
            }
            return;
        }
        if let Some(reason) = self.rust_interim_files.get(target_file.as_str()) {
            walk.abstain.get_or_insert(reason);
            return;
        }
        if let Some(target_scope) = self
            .rust_site_scope
            .get(target_file.as_str())
            .filter(|s| s.known)
        {
            if let Some(outcome) = self.rust_explicit_in(&target_file, target_scope, 0, name, 0) {
                match outcome {
                    ExplicitOutcome::Abstain(reason) => {
                        walk.abstain.get_or_insert(reason);
                    }
                    ExplicitOutcome::Blocked => {
                        walk.shadows = true;
                    }
                    ExplicitOutcome::Arm(arm) => {
                        let target_ref = mod_file_ref(self, &target_file);
                        self.rust_walk_explicit_arm(
                            target_ref,
                            &arm,
                            name,
                            accept,
                            depth + 1,
                            walk,
                        );
                    }
                }
                return;
            }
        }
        let glob_names = self.rust_glob_published_once(file, Site::of(glob.at), &target_file);
        let (published, complete) = (&glob_names.0, glob_names.1);
        match published.get(name) {
            Some(Some(decl_file)) => {
                self.rust_origin_walk(
                    mod_file_ref(self, decl_file),
                    0,
                    name,
                    accept,
                    depth + 1,
                    walk,
                );
            }
            Some(None) => {
                walk.abstain.get_or_insert("rust_glob_collision");
            }
            None if !complete => {
                walk.shadows = true;
            }
            None => {}
        }
    }

    /// Whether the trait written `trait_path` in an `impl` is provably in scope
    /// at a site (`site_scope_id` in `site_file`): the site's scopes bind the
    /// trait's own name to the trait the impl's scope names, or the trait is a
    /// prelude trait no indexed declaration shadows, or an external trait the
    /// site imports by name.
    fn rust_trait_in_scope(
        &self,
        site_file: &str,
        site_scope_id: usize,
        impl_file: &str,
        trait_path: &str,
        impl_module: &str,
    ) -> bool {
        let name = trait_path.rsplit("::").next().unwrap_or(trait_path);
        let qualified = trait_path.contains("::");
        let is_trait = |kind: SymbolKind| kind == SymbolKind::Trait;
        let impl_scope_id = self
            .rust_site_scope
            .get(impl_file)
            .and_then(|s| s.module_scope_for_path_str(impl_module))
            .unwrap_or(0);
        let origin = if let Some((mod_path, tail)) = trait_path.rsplit_once("::") {
            if mod_path == "self" {
                self.rust_item_origin(impl_file, impl_scope_id, tail, &is_trait)
            } else {
                let site_pos = self
                    .rust_site_scope
                    .get(impl_file)
                    .and_then(|s| s.scopes.get(impl_scope_id))
                    .map_or(0, |s| s.start);
                if let Some(Ok((target_mod_file, inline_chain))) =
                    self.rust_exact_module_target_from(impl_file, Site::of(site_pos), mod_path)
                {
                    if let Some(target_scope_id) = self
                        .rust_site_scope
                        .get(&target_mod_file)
                        .and_then(|s| s.module_scope_for_chain(&inline_chain))
                    {
                        self.rust_item_origin(&target_mod_file, target_scope_id, tail, &is_trait)
                    } else {
                        RustOriginOutcome::Unknown
                    }
                } else {
                    RustOriginOutcome::Unknown
                }
            }
        } else {
            self.rust_item_origin(impl_file, impl_scope_id, name, &is_trait)
        };
        match origin {
            RustOriginOutcome::One(declared) => {
                self.rust_item_origin(site_file, site_scope_id, name, &is_trait)
                    == RustOriginOutcome::One(declared)
            }
            RustOriginOutcome::Unknown => {
                (!qualified && RUST_PRELUDE_TRAITS.contains(&name))
                    || (self.rust_binds_externally(site_file, site_scope_id, name, 0) && {
                        let impl_module_path = if qualified {
                            trait_path.rsplit_once("::").map(|(m, _)| m)
                        } else {
                            self.rust_external_import_module(impl_file, name)
                        };
                        impl_module_path.is_some()
                            && impl_module_path == self.rust_external_import_module(site_file, name)
                    })
            }
            RustOriginOutcome::Abstain(_) => false,
        }
    }

    /// Whether a blanket impl declared in `target_file` belongs to the caller's
    /// own Cargo crate or a declared Cargo dependency of the caller's crate.
    ///
    /// When neither file is governed by a `Cargo.toml` manifest (e.g. standalone
    /// single-crate extractions without manifests), falls back to
    /// `rust_module_graph.shares_crate_or_unowned`.
    pub(super) fn rust_blanket_target_in_crate_scope(
        &self,
        caller_file: &str,
        target_file: &str,
    ) -> bool {
        if caller_file == target_file {
            return true;
        }
        let caller_manifest =
            devmap_extract::gomod::owning_rust_crate(&self.rust_manifest_crates, caller_file);
        let target_manifest =
            devmap_extract::gomod::owning_rust_crate(&self.rust_manifest_crates, target_file);
        match (caller_manifest, target_manifest) {
            (Some(caller), Some(target)) => {
                if caller.dir == target.dir {
                    return true;
                }
                caller.dependencies.iter().any(|dep| {
                    if dep.unresolved_inherited {
                        return false;
                    }
                    if let Some(dep_path) = &dep.path {
                        return Self::normalize_rel(&dep_path.base, &dep_path.path).as_deref()
                            == Some(target.dir.as_str());
                    }
                    dep.package_name()
                        .is_some_and(|pkg| target.names.iter().any(|n| n == pkg))
                })
            }
            (None, None) => self
                .rust_module_graph
                .shares_crate_or_unowned(caller_file, target_file),
            _ => false,
        }
    }

    /// Whether the trait of a Rust blanket impl method `(target_file,
    /// target_symbol)` is provably in scope at the call site in `caller_file`.
    pub(super) fn rust_blanket_trait_in_scope(
        &self,
        caller_file: &str,
        site_pos: Option<usize>,
        scope: Option<&str>,
        target_file: &str,
        target_symbol: &str,
        method: &str,
    ) -> bool {
        if self.rust_interim_files.contains_key(caller_file) {
            return false;
        }
        let Some(site_scope) = self
            .rust_site_scope
            .get(caller_file)
            .filter(|s| s.is_known())
        else {
            return false;
        };
        let site_scope_id = if let Some(pos) = site_pos {
            site_scope.scope_at(pos)
        } else {
            let module_path = scope
                .and_then(|s| s.rsplit_once("::").map(|(m, _)| m))
                .unwrap_or("");
            site_scope
                .module_scope_for_path_str(module_path)
                .unwrap_or(0)
        };
        let Some(local) = target_symbol.strip_prefix(&format!("{target_file}::")) else {
            return false;
        };
        let Some((owner, _)) = local.rsplit_once('.') else {
            return false;
        };
        let owner_tail = owner.rsplit(['.', ':']).next().unwrap_or(owner);
        let Some(records) = self.rust_method_impls.get(&(
            target_file.to_string(),
            owner_tail.to_string(),
            method.to_string(),
        )) else {
            return false;
        };
        records
            .iter()
            .filter(|record| record.symbol == target_symbol)
            .any(|record| match &record.kind {
                devmap_extract::model::RustImplKind::TraitImpl { trait_path } => self
                    .rust_trait_in_scope(
                        caller_file,
                        site_scope_id,
                        target_file,
                        trait_path,
                        &record.module,
                    ),
                _ => false,
            })
    }

    fn rust_external_import_module(&self, file: &str, name: &str) -> Option<&str> {
        self.external_imports
            .get(file)?
            .get(name)
            .map(String::as_str)
    }

    fn rust_binds_externally(
        &self,
        file: &str,
        mut level: usize,
        name: &str,
        depth: usize,
    ) -> bool {
        if depth > Self::RUST_ORIGIN_MAX_DEPTH || self.rust_interim_files.contains_key(file) {
            return false;
        }
        let Some(scope) = self.rust_site_scope.get(file).filter(|s| s.known) else {
            return false;
        };
        if level >= scope.scopes.len() {
            return false;
        }
        loop {
            if let Some(outcome) = self.rust_explicit_in(file, scope, level, name, 0) {
                return match outcome {
                    ExplicitOutcome::Blocked => true,
                    ExplicitOutcome::Arm(ExplicitArm::Named {
                        in_file_target: Some(target_scope),
                        imported,
                        ..
                    }) => self.rust_binds_externally(file, target_scope, imported, depth + 1),
                    ExplicitOutcome::Arm(ExplicitArm::Named {
                        target: Some((tf, tn)),
                        ..
                    }) => {
                        !(tf == file && tn == name)
                            && self.rust_binds_externally(tf, 0, tn, depth + 1)
                    }
                    ExplicitOutcome::Arm(ExplicitArm::Named { target: None, .. }) => true,
                    _ => false,
                };
            }
            let is_module = scope.scopes[level].module;
            for g in scope.globs.iter().filter(|g| g.scope == level) {
                if let Some(n) = g.in_file_supers {
                    if is_module {
                        if let Some(target) = scope.climb(level, n) {
                            if self.rust_binds_externally(file, target, name, depth + 1) {
                                return true;
                            }
                        }
                    }
                    continue;
                }
                if !is_module {
                    match self.rust_glob_names.get(&(file.to_string(), g.at)) {
                        None => return true,
                        Some(provided) => match provided.get(name) {
                            Some(Some((tf, tn))) => {
                                return self.rust_binds_externally(tf, 0, tn, depth + 1);
                            }
                            Some(None) => return true,
                            None => {}
                        },
                    }
                } else if let Some(target_file) = self
                    .resolve_import_path(file, "rust", &g.specifier)
                    .map(ResolvedImportTarget::into_path)
                {
                    if target_file != file {
                        let glob_names =
                            self.rust_glob_published_once(file, Site::of(g.at), &target_file);
                        let (published, complete) = (&glob_names.0, glob_names.1);
                        match published.get(name) {
                            Some(Some(decl)) => {
                                if self.rust_binds_externally(decl, 0, name, depth + 1) {
                                    return true;
                                }
                            }
                            Some(None) => return false,
                            None if !complete => return true,
                            None => {}
                        }
                    }
                } else {
                    return true;
                }
            }
            if is_module {
                break;
            }
            match scope.scopes[level].parent {
                Some(parent) => level = parent,
                None => break,
            }
        }
        false
    }

    fn rust_impl_reads_as_home(
        &self,
        impl_file: &str,
        record: &RustImplRecord,
        home: &(String, String),
    ) -> bool {
        if record.owner.contains('.') {
            return impl_file == home.0 && record.owner == home.1;
        }
        let Some(impl_scope) = self.rust_site_scope.get(impl_file) else {
            return false;
        };
        let Some(impl_scope_id) = impl_scope.module_scope_for_path_str(&record.module) else {
            return false;
        };
        if let Some((mod_path, tail)) = record.owner.rsplit_once("::") {
            if mod_path == "self" {
                return self.rust_type_origin(impl_file, impl_scope_id, tail)
                    == RustOriginOutcome::One(home.clone());
            }
            let site_pos = impl_scope.scopes.get(impl_scope_id).map_or(0, |s| s.start);
            if let Some(Ok((target_mod_file, inline_chain))) =
                self.rust_exact_module_target_from(impl_file, Site::of(site_pos), mod_path)
            {
                if let Some(target_scope_id) = self
                    .rust_site_scope
                    .get(&target_mod_file)
                    .and_then(|s| s.module_scope_for_chain(&inline_chain))
                {
                    return self.rust_type_origin(&target_mod_file, target_scope_id, tail)
                        == RustOriginOutcome::One(home.clone());
                }
            }
            return false;
        }
        self.rust_type_origin(impl_file, impl_scope_id, &record.owner)
            == RustOriginOutcome::One(home.clone())
    }

    /// Which method `Type::callee(..)` means among the `hits` of `type_methods`
    /// for the type declared at `home`, written at `site_file` in `site_scope_id`:
    /// §13 `R-inherent`.
    pub(super) fn rust_pick_method(
        &self,
        home: &(String, String),
        hits: &[(String, String)],
        callee: &str,
        site_file: &str,
        site_scope_id: usize,
    ) -> RustPick {
        let (_, ty) = home;
        let mut uniq_hits: Vec<&(String, String)> = hits.iter().collect();
        uniq_hits.sort();
        uniq_hits.dedup();
        if let Some(reason) = uniq_hits
            .iter()
            .find_map(|(impl_file, _)| self.rust_interim_files.get(impl_file))
        {
            return RustPick::Abstain((*reason).to_string());
        }
        let mut candidates: Vec<(&str, &str, Option<&RustImplRecord>)> = Vec::new();
        for (impl_file, symbol) in uniq_hits {
            let tail = ty.rsplit("::").next().unwrap_or(ty);
            match self.rust_method_impls.get(&(
                impl_file.clone(),
                tail.to_string(),
                callee.to_string(),
            )) {
                Some(records) => {
                    let matching: Vec<&RustImplRecord> = records
                        .iter()
                        .filter(|r| r.symbol.is_empty() || r.symbol == *symbol)
                        .collect();
                    let iter = if matching.is_empty() {
                        records.iter().collect::<Vec<_>>()
                    } else {
                        matching
                    };
                    for record in iter {
                        if self.rust_impl_reads_as_home(impl_file, record, home) {
                            candidates.push((impl_file, symbol, Some(record)));
                        }
                    }
                }
                None => {
                    if self.rust_impl_row_files.contains(impl_file.as_str()) {
                        return RustPick::Abstain("rust_impl_owner_not_ranked".to_string());
                    }
                    if self
                        .rust_site_scope
                        .get(impl_file.as_str())
                        .and_then(|s| s.module_scope_for_path_str(""))
                        .is_some_and(|scope_id| {
                            self.rust_type_origin(impl_file, scope_id, ty)
                                == RustOriginOutcome::One(home.clone())
                        })
                    {
                        candidates.push((impl_file, symbol, None));
                    }
                }
            }
        }
        if candidates.is_empty() {
            return RustPick::None;
        }
        if candidates.iter().any(|(_, _, rec)| rec.is_none()) {
            let mut targets: Vec<(&str, &str)> = candidates
                .iter()
                .map(|(file, sym, _)| (*file, *sym))
                .collect();
            targets.dedup();
            return match targets.as_slice() {
                [(file, sym)] => RustPick::One(((*file).to_string(), (*sym).to_string())),
                _ => RustPick::None,
            };
        }
        let pick = |targets: &BTreeSet<(&str, &str)>, require_cfg: bool| {
            let mut it = targets.iter();
            match (it.next(), it.next()) {
                (Some((file, sym)), None) => {
                    Some(RustPick::One(((*file).to_string(), (*sym).to_string())))
                }
                (Some((first_file, _)), Some(_))
                    if targets.iter().all(|(f, s)| {
                        *f == *first_file
                            && (!require_cfg
                                || self
                                    .rust_cfg_bodies
                                    .contains(&((*f).to_string(), (*s).to_string())))
                    }) =>
                {
                    let owned: Vec<(String, String)> = targets
                        .iter()
                        .map(|(f, s)| ((*f).to_string(), (*s).to_string()))
                        .collect();
                    let refs: Vec<&(String, String)> = owned.iter().collect();
                    Self::one_cfg_identity(&refs).cloned().map(RustPick::One)
                }
                _ => None,
            }
        };
        let inherent: BTreeSet<(&str, &str)> = candidates
            .iter()
            .filter(|(_, _, rec)| {
                rec.is_some_and(|r| matches!(r.kind, devmap_extract::model::RustImplKind::Inherent))
            })
            .map(|(file, sym, _)| (*file, *sym))
            .collect();
        if !inherent.is_empty() {
            let require_cfg = candidates.iter().any(|(_, _, rec)| {
                rec.is_some_and(|r| {
                    matches!(r.kind, devmap_extract::model::RustImplKind::Inherent) && r.specialized
                })
            });
            return pick(&inherent, require_cfg)
                .unwrap_or_else(|| RustPick::Abstain("rust_two_inherent_candidates".to_string()));
        }
        let declared: BTreeSet<(&str, &str)> = candidates
            .iter()
            .filter(|(_, _, rec)| {
                rec.is_some_and(|r| {
                    matches!(r.kind, devmap_extract::model::RustImplKind::TraitDecl)
                })
            })
            .map(|(file, sym, _)| (*file, *sym))
            .collect();
        if let Some(found) = pick(&declared, true) {
            return found;
        }
        let has_trait_impl = candidates.iter().any(|(_, _, rec)| {
            rec.is_some_and(|r| {
                matches!(
                    r.kind,
                    devmap_extract::model::RustImplKind::TraitImpl { .. }
                )
            })
        });
        if !has_trait_impl {
            return RustPick::None;
        }
        let in_scope: BTreeSet<(&str, &str)> = candidates
            .iter()
            .filter(|(impl_file, _, rec)| {
                rec.is_some_and(|r| match &r.kind {
                    devmap_extract::model::RustImplKind::TraitImpl { trait_path } => self
                        .rust_trait_in_scope(
                            site_file,
                            site_scope_id,
                            impl_file,
                            trait_path,
                            &r.module,
                        ),
                    _ => false,
                })
            })
            .map(|(file, sym, _)| (*file, *sym))
            .collect();
        if in_scope.is_empty() {
            return RustPick::Abstain("rust_trait_not_provably_in_scope".to_string());
        }
        pick(&in_scope, true)
            .unwrap_or_else(|| RustPick::Abstain("rust_trait_candidates_ambiguous".to_string()))
    }

    pub(super) fn rust_pick_method_cached<'a>(
        &self,
        cache: &mut RustPathCache<'a>,
        home: (&'a str, &'a str),
        hits: &[(String, String)],
        callee: &'a str,
        site_file: &str,
        site_scope_id: usize,
    ) -> RustPick {
        let (home_file, home_ty) = home;
        let key = (site_scope_id, home_file, home_ty, callee);
        if let Some(cached) = cache.picks.get(&key) {
            return cached.clone();
        }
        let owned_home = (home_file.to_string(), home_ty.to_string());
        let picked = self.rust_pick_method(&owned_home, hits, callee, site_file, site_scope_id);
        cache.picks.insert(key, picked.clone());
        picked
    }

    /// `Type::assoc_fn(..)` and `Self::assoc_fn(..)` written in `ext`, bound to
    /// the method of the type the written name denotes under `R-use-scope` and
    /// `R-inherent`.
    pub(super) fn rust_type_path_call<'a>(
        &'a self,
        ext: &'a Extraction,
        call: &'a ExtractedCall,
        receiver: &'a str,
        cache: &mut RustPathCache<'a>,
    ) -> Option<Resolution> {
        if !self.rung_enabled(super::RUST_TYPE_PATH_RUNG) {
            return None;
        }
        let file = ext.file_path.as_str();
        let caller = call.caller_symbol.as_deref();
        let scope = self.rust_site_scope.get(file)?;
        let site_scope_id = scope.scope_at(call.span.start_byte);

        // Perf opt #2: before touching `rust_generic_receiver_type`,
        // `local_binding_at`, `scope_declares_local`, or `OriginWalk`, skip
        // anything `type_methods` does not carry unless `receiver` is `Self`, a
        // renamed `use ... as Alias`, or declared locally in this file (such as
        // a function-local struct `rs.g3c`).
        let is_self = receiver == "Self";
        if !is_self {
            if !Self::is_plain_ident(receiver)
                || !receiver.starts_with(|c: char| c.is_ascii_uppercase())
            {
                return None;
            }
            let direct_hit = self.type_methods.contains_key(&(
                LangFamily::Rust,
                receiver.to_string(),
                call.callee_name.clone(),
            ));
            if !direct_hit
                && !self.rust_aliased_names.contains(receiver)
                && !scope.has_decl_named(receiver)
            {
                return None;
            }
        }

        let lookup_name: String = if is_self {
            let enclosing = self.self_type_at(file, LangFamily::Rust, caller?)?;
            if self.symbol_kind_in(file, &enclosing) == Some(SymbolKind::Trait) {
                return None;
            }
            enclosing
        } else {
            let not_a_generic = self
                .rust_generic_receiver_type(file, LangFamily::Rust, caller, receiver.to_string())
                .is_some_and(|ty| ty == receiver);
            if !not_a_generic
                || ext
                    .local_binding_at(call.span.start_byte, receiver)
                    .is_some()
                || (self
                    .uppercase_local_names
                    .contains(&(file.to_string(), receiver.to_string()))
                    && caller.is_some_and(|s| self.scope_declares_local(file, s, receiver)))
            {
                return None;
            }
            receiver.to_string()
        };

        let unresolved = |reason: &str| {
            Some(Resolution::Unresolved {
                reason: reason.to_string(),
            })
        };
        if let Some(reason) = self.rust_interim_files.get(file) {
            return unresolved(reason);
        }
        if scope.is_in_gated_twin_module(site_scope_id) {
            return unresolved("rust_cfg_variant_module");
        }

        let home_scope_id = if is_self {
            scope.module_of(site_scope_id)
        } else {
            site_scope_id
        };

        // Function-local type (`rs.g3c`): when `lookup_name` is declared in a
        // non-module block enclosing the call site (`fn local_g3() { struct Dup;
        // impl Dup { fn new_g3() {} } Dup::new_g3(); }`), its methods are filed
        // under `<fn>.<Type>` rather than `<Type>` so it shadows imports without
        // colliding with module-level `<Type>`.
        if !is_self {
            if let Some(caller_sym) = caller {
                if let Some(decls) = scope.decls.get(&lookup_name) {
                    if let Some(local_decl) = decls.iter().find(|d| {
                        d.scope != 0
                            && !scope.scopes[d.scope].module
                            && scope.scopes[d.scope].start <= call.span.start_byte
                            && call.span.start_byte < scope.scopes[d.scope].end
                    }) {
                        if local_decl.cfg_gated {
                            match self.rust_type_origin(file, home_scope_id, &lookup_name) {
                                RustOriginOutcome::Abstain(reason) => return unresolved(reason),
                                RustOriginOutcome::Unknown => return None,
                                RustOriginOutcome::One(_) => {}
                            }
                        }
                        if let Some(fn_short) = caller_sym.rsplit("::").next() {
                            let scoped_owner = format!("{fn_short}.{lookup_name}");
                            if let Some(hits) = self.type_methods.get(&(
                                LangFamily::Rust,
                                scoped_owner.clone(),
                                call.callee_name.clone(),
                            )) {
                                let home = (file.to_string(), scoped_owner.clone());
                                match self.rust_pick_method(
                                    &home,
                                    hits,
                                    &call.callee_name,
                                    file,
                                    site_scope_id,
                                ) {
                                    RustPick::One((target_file, target_symbol)) => {
                                        return Some(Resolution::ReceiverType {
                                            target_symbol,
                                            target_file,
                                            receiver_type: scoped_owner,
                                        });
                                    }
                                    RustPick::Abstain(reason) => return unresolved(&reason),
                                    RustPick::None => return None,
                                }
                            }
                            return None;
                        }
                    }
                }
            }
        }

        let origin = if is_self {
            // `lookup_name` is owned by this call's enclosing type.
            self.rust_type_origin(file, home_scope_id, &lookup_name)
        } else if let Some(cached) = cache.origins.get(&(home_scope_id, receiver)) {
            cached.clone()
        } else {
            let computed = self.rust_type_origin(file, home_scope_id, receiver);
            cache
                .origins
                .insert((home_scope_id, receiver), computed.clone());
            computed
        };

        let home = match origin {
            RustOriginOutcome::One(home) => home,
            RustOriginOutcome::Abstain(reason) => return unresolved(reason),
            RustOriginOutcome::Unknown => return None,
        };
        let tail = home.1.rsplit("::").next().unwrap_or(&home.1);
        let ((_, k_ty, k_callee), hits) = self.type_methods.get_key_value(&(
            LangFamily::Rust,
            tail.to_string(),
            call.callee_name.clone(),
        ))?;
        let picked = self.rust_pick_method_cached(
            cache,
            (self.interned_file(&home.0)?, k_ty.as_str()),
            hits,
            k_callee.as_str(),
            file,
            site_scope_id,
        );
        match picked {
            RustPick::One((target_file, target_symbol)) => {
                if let RustVisResult::Hidden { reason } = self.rust_home_and_member_visible_at(
                    file,
                    Site::of(call.span.start_byte),
                    &home.0,
                    &home.1,
                    &target_file,
                    &target_symbol,
                ) {
                    return unresolved(&reason);
                }
                Some(Resolution::ReceiverType {
                    target_symbol,
                    target_file,
                    receiver_type: home.1,
                })
            }
            RustPick::None => None,
            RustPick::Abstain(reason) => unresolved(&reason),
        }
    }

    fn interned_file<'a>(&'a self, file: &str) -> Option<&'a str> {
        self.file_symbols
            .get_key_value(file)
            .map(|(k, _)| k.as_str())
    }

    /// `self.method(..)` written in a method of `enclosing`, when the `impl`
    /// that declares `method` sits in another file.
    pub(super) fn rust_self_method_elsewhere(
        &self,
        file: &str,
        site_pos: usize,
        enclosing: &str,
        method: &str,
        hits: &[(String, String)],
    ) -> Option<(String, String)> {
        if !self.rung_enabled(super::RUST_TYPE_PATH_RUNG) {
            return None;
        }
        if self.symbol_kind_in(file, enclosing) == Some(SymbolKind::Trait)
            || self.rust_interim_files.contains_key(file)
        {
            return None;
        }
        let scope = self.rust_site_scope.get(file)?;
        let site_scope_id = scope.scope_at(site_pos);
        let module_scope_id = scope.module_of(site_scope_id);
        let home = self
            .rust_type_origin(file, module_scope_id, enclosing)
            .one()?;
        match self.rust_pick_method(&home, hits, method, file, site_scope_id) {
            RustPick::One((target_file, target_symbol)) => {
                if matches!(
                    self.rust_item_visible_at(
                        LangFamily::Rust,
                        file,
                        Site::of(site_pos),
                        &target_file,
                        &target_symbol,
                    ),
                    RustVisResult::Hidden { .. }
                ) {
                    return None;
                }
                Some((target_file, target_symbol))
            }
            _ => None,
        }
    }

    /// Resolve a `Type::assoc_fn` value reference through `R-use-scope` and
    /// `R-inherent`, so trait impls require the trait in scope just like calls.
    pub(super) fn rust_type_value_target(
        &self,
        file: &str,
        receiver: &str,
        method: &str,
        site: Site,
    ) -> Option<(String, String)> {
        if self.rust_interim_files.contains_key(file) {
            return None;
        }
        let scope = self.rust_site_scope.get(file).filter(|s| s.is_known())?;
        let site_scope_id = scope.scope_at(site.pos);
        if scope.is_in_gated_twin_module(site_scope_id) {
            return None;
        }
        let home = self.rust_type_origin(file, site_scope_id, receiver).one()?;
        let tail = home.1.rsplit("::").next().unwrap_or(&home.1);
        let hits =
            self.type_methods
                .get(&(LangFamily::Rust, tail.to_string(), method.to_string()))?;
        match self.rust_pick_method(&home, hits, method, file, site_scope_id) {
            RustPick::One((target_file, target_symbol)) => {
                if matches!(
                    self.rust_home_and_member_visible_at(
                        file,
                        site,
                        &home.0,
                        &home.1,
                        &target_file,
                        &target_symbol,
                    ),
                    RustVisResult::Hidden { .. }
                ) {
                    return None;
                }
                Some((target_file, target_symbol))
            }
            _ => None,
        }
    }

    /// Whether a default trait method reached through `supertype_method` for
    /// `self.m()` is provably in scope at the call site.
    pub(super) fn rust_self_supertype_trait_in_scope(
        &self,
        file: &str,
        site_pos: usize,
        enclosing: &str,
        target_file: &str,
        trait_name: &str,
    ) -> bool {
        if self.rust_interim_files.contains_key(file) {
            return false;
        }
        let Some(scope) = self.rust_site_scope.get(file).filter(|s| s.is_known()) else {
            return false;
        };
        if self.symbol_kind_in(file, enclosing) == Some(SymbolKind::Trait) {
            return true;
        }
        let site_scope_id = scope.scope_at(site_pos);
        match self.rust_item_origin(file, site_scope_id, trait_name, &|kind| {
            kind == SymbolKind::Trait
        }) {
            RustOriginOutcome::One((decl_file, decl_sym)) => {
                decl_file == target_file && decl_sym == trait_name
            }
            RustOriginOutcome::Unknown => RUST_PRELUDE_TRAITS.contains(&trait_name),
            RustOriginOutcome::Abstain(_) => false,
        }
    }
}

fn mod_file_ref<'a>(resolver: &'a Resolver, file: &str) -> &'a str {
    resolver
        .file_symbols
        .get_key_value(file)
        .map_or("", |(k, _)| k.as_str())
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub(super) struct ModuleInstance {
    pub(super) crate_id: u32,
    pub(super) path: Vec<String>,
    pub(super) via_path_attr: bool,
    pub(super) base_dir: String,
    pub(super) parent_file: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub(super) struct CrateRootInfo {
    pub(super) root_file: String,
    pub(super) src_dir: String,
}

#[derive(Debug, Clone)]
struct RawModDecl {
    mod_name: String,
    inline_prefix: Vec<String>,
    specifier_tail: String,
    is_path_attr: bool,
}

/// Root-down Rust crate-instance and module-parent graph, built once per
/// snapshot inside `rust_site_scope`. Replaces both `rust_path_modules` and
/// `rust_crate_src_root`.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub(super) struct RustModuleGraph {
    crate_roots: Vec<CrateRootInfo>,
    crate_id_by_root: TrackedMap<String, u32>,
    instances: TrackedMap<String, Vec<ModuleInstance>>,
    /// `(crate_id, module_path)` -> module file path (includes crate root at path `[]`).
    crate_module_map: TrackedMap<(u32, Vec<String>), String>,
    /// `(crate_id, module_path)` keys claimed by more than one module file shape (`foo.rs` + `foo/mod.rs`).
    ambiguous_mod_paths: BTreeSet<(u32, Vec<String>)>,
    /// `(crate_id, module_path)` -> `(host_file, inline_chain)` for inline modules.
    inline_module_map: TrackedMap<(u32, Vec<String>), (String, Vec<String>)>,
    /// Fallback `<pkg>/src` directories that have no indexed crate root file.
    fallback_src_crates: BTreeMap<String, u32>,
    crate_sets: Vec<Vec<u32>>,
    crate_set_of: TrackedMap<String, usize>,
}

impl Default for RustModuleGraph {
    fn default() -> Self {
        Self {
            crate_roots: Vec::new(),
            crate_id_by_root: TrackedMap::new(TableId::RustModuleGraphCrateIdByRoot),
            instances: TrackedMap::new(TableId::RustModuleGraphInstances),
            crate_module_map: TrackedMap::new(TableId::RustModuleGraphCrateModuleMap),
            ambiguous_mod_paths: BTreeSet::new(),
            inline_module_map: TrackedMap::new(TableId::RustModuleGraphInlineModuleMap),
            fallback_src_crates: BTreeMap::new(),
            crate_sets: Vec::new(),
            crate_set_of: TrackedMap::new(TableId::RustModuleGraphCrateSetOf),
        }
    }
}

impl RustModuleGraph {
    pub(super) fn write_fingerprints(&self, out: &mut deps::BucketMap) {
        use std::hash::Hash as _;
        self.crate_id_by_root.write_fingerprints(out);
        self.crate_module_map.write_fingerprints(out);
        self.inline_module_map.write_fingerprints(out);

        // `instances` entries reference `crate_roots[crate_id]`, so include the
        // resolved `CrateRootInfo` in each file's fingerprint.
        for (file, insts) in self.instances.as_untracked() {
            let mut h = deps::DetHasher::new();
            insts.len().hash(&mut h);
            for inst in insts {
                deps::fingerprint_debug(inst, &mut h);
                if let Some(root) = self.crate_roots.get(inst.crate_id as usize) {
                    deps::fingerprint_debug(root, &mut h);
                }
            }
            deps::write_entry(
                out,
                TableId::RustModuleGraphInstances,
                file,
                h.finish_non_zero(),
            );
        }

        // `crate_set_of` maps file -> index into `crate_sets`; hash the
        // resolved crate set so set-content changes always invalidate.
        for (file, &set_id) in self.crate_set_of.as_untracked() {
            let mut h = deps::DetHasher::new();
            set_id.hash(&mut h);
            if let Some(ids) = self.crate_sets.get(set_id) {
                ids.fingerprint(&mut h);
                for &cid in ids {
                    if let Some(root) = self.crate_roots.get(cid as usize) {
                        deps::fingerprint_debug(root, &mut h);
                    }
                }
            }
            deps::write_entry(
                out,
                TableId::RustModuleGraphCrateSetOf,
                file,
                h.finish_non_zero(),
            );
        }
    }
    fn dir_of(file: &str) -> String {
        file.rsplit_once('/')
            .map(|(dir, _)| dir.to_string())
            .unwrap_or_default()
    }

    fn join_dir(dir: &str, rest: &str) -> String {
        if dir.is_empty() {
            rest.to_string()
        } else if rest.is_empty() {
            dir.to_string()
        } else {
            format!("{dir}/{rest}")
        }
    }

    fn file_stem(file: &str) -> &str {
        file.rsplit('/')
            .next()
            .unwrap_or(file)
            .strip_suffix(".rs")
            .unwrap_or_default()
    }

    fn is_entry_under(rel: &str, prefix: &str) -> bool {
        let Some(rest) = rel.strip_prefix(prefix) else {
            return false;
        };
        if let Some(stem) = rest.strip_suffix("/main.rs") {
            !stem.is_empty() && !stem.contains('/')
        } else {
            !rest.is_empty() && !rest.contains('/') && rest.ends_with(".rs")
        }
    }

    fn matches_cargo_layout(rel: &str) -> bool {
        matches!(rel, "build.rs" | "src/lib.rs" | "src/main.rs")
            || Self::is_entry_under(rel, "src/bin/")
            || Self::is_entry_under(rel, "tests/")
            || Self::is_entry_under(rel, "examples/")
            || Self::is_entry_under(rel, "benches/")
    }

    fn tail_matches_cargo_layout(file: &str) -> bool {
        for marker in ["src/", "tests/", "examples/", "benches/"] {
            if file.starts_with(marker) && Self::matches_cargo_layout(file) {
                return true;
            }
            let needle = format!("/{marker}");
            if let Some(idx) = file.rfind(&needle) {
                if Self::matches_cargo_layout(&file[idx + 1..]) {
                    return true;
                }
            }
        }
        false
    }

    fn child_dir_for_file(file: &str, is_root: bool, via_path_attr: bool) -> String {
        let dir = Self::dir_of(file);
        let stem = Self::file_stem(file);
        if is_root || via_path_attr || matches!(stem, "mod" | "lib" | "main") || stem.is_empty() {
            dir
        } else {
            Self::join_dir(&dir, stem)
        }
    }

    fn resolve_mod_target(
        rust_files: &BTreeSet<&str>,
        file_dir: &str,
        base_dir: &str,
        decl: &RawModDecl,
    ) -> Option<String> {
        if decl.is_path_attr {
            // In Rust, `#[path = "..."]` is relative to the declaring source file's directory
            // (+ any enclosing inline `mod` names).
            let mut dir = file_dir.to_string();
            for seg in &decl.inline_prefix {
                dir = Self::join_dir(&dir, seg);
            }
            if let Some(joined) = crate::importpath::normalize_rel(&dir, &decl.specifier_tail) {
                if decl.specifier_tail.ends_with(".rs") {
                    if rust_files.contains(joined.as_str()) {
                        return Some(joined);
                    }
                } else {
                    for cand in [format!("{joined}/mod.rs"), format!("{joined}.rs"), joined] {
                        if rust_files.contains(cand.as_str()) {
                            return Some(cand);
                        }
                    }
                }
            }
            None
        } else {
            let mut dir = base_dir.to_string();
            for seg in &decl.inline_prefix {
                dir = Self::join_dir(&dir, seg);
            }
            let joined = crate::importpath::normalize_rel(&dir, &decl.mod_name)?;
            let flat = format!("{joined}.rs");
            let nested = format!("{joined}/mod.rs");
            match (
                rust_files.contains(flat.as_str()),
                rust_files.contains(nested.as_str()),
            ) {
                (true, false) => Some(flat),
                (false, true) => Some(nested),
                _ => None,
            }
        }
    }

    pub(super) fn build(
        extractions: &[Extraction],
        manifests: &[RustCrateManifest],
        rust_site_scope: &BTreeMap<String, RustFileScope>,
    ) -> Self {
        let rust_exts: Vec<&Extraction> = extractions
            .iter()
            .filter(|ext| LangFamily::from_lang(&ext.language) == LangFamily::Rust)
            .collect();
        let rust_files: BTreeSet<&str> = rust_exts.iter().map(|e| e.file_path.as_str()).collect();
        if rust_files.is_empty() {
            return Self::default();
        }

        let declared_roots: BTreeSet<&str> = manifests
            .iter()
            .flat_map(|m| m.lib_path.iter().chain(&m.bin_paths))
            .map(String::as_str)
            .collect();

        let mut mod_decls: BTreeMap<&str, Vec<RawModDecl>> = BTreeMap::new();
        let mut path_attr_targets: BTreeSet<String> = BTreeSet::new();
        for ext in &rust_exts {
            let file_scope = rust_site_scope.get(&ext.file_path);
            let mut list = Vec::new();
            for imp in &ext.imports {
                let Some(mod_name) = rust_mod_declaration_name(&imp.raw_import) else {
                    continue;
                };
                let Some(spec) = imp.module_specifier.strip_prefix("self::") else {
                    continue;
                };
                let is_path_attr = spec.ends_with(".rs")
                    || spec.contains('/')
                    || spec.starts_with('.')
                    || (!spec.contains("::") && spec != mod_name);
                let inline_prefix = if is_path_attr {
                    file_scope
                        .map(|s| s.inline_chain_at(imp.span.start_byte))
                        .unwrap_or_default()
                } else {
                    let mut segs: Vec<String> = spec.split("::").map(String::from).collect();
                    segs.pop();
                    segs
                };
                let decl = RawModDecl {
                    mod_name: mod_name.to_string(),
                    inline_prefix,
                    specifier_tail: spec.to_string(),
                    is_path_attr,
                };
                if is_path_attr {
                    let file_dir = Self::dir_of(&ext.file_path);
                    if let Some(target) =
                        Self::resolve_mod_target(&rust_files, &file_dir, &file_dir, &decl)
                    {
                        path_attr_targets.insert(target);
                    }
                }
                list.push(decl);
            }
            if !list.is_empty() {
                mod_decls.insert(ext.file_path.as_str(), list);
            }
        }

        // Collect all src/ dirs so we know whether a `<dir>/build.rs` sits beside a crate.
        let src_parents: BTreeSet<String> = rust_files
            .iter()
            .filter_map(|f| {
                if f.starts_with("src/") {
                    Some(String::new())
                } else {
                    f.rsplit_once("/src/").map(|(p, _)| p.to_string())
                }
            })
            .collect();

        let mut root_files: BTreeSet<String> = BTreeSet::new();
        for &file in &rust_files {
            if declared_roots.contains(file) {
                root_files.insert(file.to_string());
                continue;
            }
            let pkg = rust_crate_key_in(manifests, file);
            if pkg != NO_MANIFEST {
                let rel = if pkg.is_empty() {
                    file
                } else {
                    file.strip_prefix(&format!("{pkg}/")).unwrap_or(file)
                };
                if Self::matches_cargo_layout(rel) {
                    root_files.insert(file.to_string());
                    continue;
                }
            } else if Self::tail_matches_cargo_layout(file) {
                root_files.insert(file.to_string());
                continue;
            }
            let file_name = file.rsplit('/').next().unwrap_or(file);
            if file_name == "main.rs" && !path_attr_targets.contains(file) {
                root_files.insert(file.to_string());
                continue;
            }
            if file_name == "build.rs" && src_parents.contains(&Self::dir_of(file)) {
                root_files.insert(file.to_string());
            }
        }

        let mut graph = Self::default();
        for root in root_files {
            let crate_id = graph.crate_roots.len() as u32;
            let src_dir = Self::dir_of(&root);
            graph.crate_roots.push(CrateRootInfo {
                root_file: root.clone(),
                src_dir: src_dir.clone(),
            });
            graph.crate_id_by_root.insert(root.clone(), crate_id);

            let mut queue: Vec<(String, Vec<String>, bool, Option<String>)> =
                vec![(root.clone(), Vec::new(), false, None)];
            let mut visits_by_file: BTreeMap<String, usize> = BTreeMap::new();
            let mut seen_nodes: BTreeSet<(String, Vec<String>)> = BTreeSet::new();

            while let Some((file, path, via_path_attr, parent_file)) = queue.pop() {
                if !seen_nodes.insert((file.clone(), path.clone())) {
                    continue;
                }
                let visits = visits_by_file.entry(file.clone()).or_default();
                if *visits >= 4 {
                    continue;
                }
                *visits += 1;

                let is_root = path.is_empty();
                let base_dir = Self::child_dir_for_file(&file, is_root, via_path_attr);
                graph
                    .crate_module_map
                    .entry((crate_id, path.clone()))
                    .or_insert_with(|| file.clone());
                graph
                    .instances
                    .entry(file.clone())
                    .or_default()
                    .push(ModuleInstance {
                        crate_id,
                        path: path.clone(),
                        via_path_attr,
                        base_dir: base_dir.clone(),
                        parent_file,
                    });

                if let Some(scope) = rust_site_scope.get(&file) {
                    for inline_chain in scope.inline_module_chains() {
                        let mut full = path.clone();
                        full.extend(inline_chain.iter().cloned());
                        graph
                            .inline_module_map
                            .entry((crate_id, full))
                            .or_insert_with(|| (file.clone(), inline_chain));
                    }
                }

                if let Some(decls) = mod_decls.get(file.as_str()) {
                    let file_dir = Self::dir_of(&file);
                    for decl in decls {
                        let mut child_path = path.clone();
                        child_path.extend(decl.inline_prefix.iter().cloned());
                        child_path.push(decl.mod_name.clone());
                        let Some(target) =
                            Self::resolve_mod_target(&rust_files, &file_dir, &base_dir, decl)
                        else {
                            // If both `foo.rs` and `foo/mod.rs` exist, mark ambiguous so fallback never picks one.
                            if !decl.is_path_attr {
                                let mut dir = base_dir.clone();
                                for seg in &decl.inline_prefix {
                                    dir = Self::join_dir(&dir, seg);
                                }
                                if let Some(joined) =
                                    crate::importpath::normalize_rel(&dir, &decl.mod_name)
                                {
                                    if rust_files.contains(format!("{joined}.rs").as_str())
                                        && rust_files.contains(format!("{joined}/mod.rs").as_str())
                                    {
                                        graph.ambiguous_mod_paths.insert((crate_id, child_path));
                                    }
                                }
                            }
                            continue;
                        };
                        if target == file {
                            continue;
                        }
                        queue.push((target, child_path, decl.is_path_attr, Some(file.clone())));
                    }
                }
            }
        }

        // Associate unclaimed files inside `<pkg>/src/` with that `<pkg>/src`'s
        // primary crate (`lib.rs`, else `main.rs`), or create a synthetic crate
        // for partial `src/` fixtures that have no root file at all.
        let mut primary_src_crates: BTreeMap<String, u32> = BTreeMap::new();
        for (id, info) in graph.crate_roots.iter().enumerate() {
            if info.src_dir == "src" || info.src_dir.ends_with("/src") {
                let is_lib =
                    info.root_file == "src/lib.rs" || info.root_file.ends_with("/src/lib.rs");
                let is_main =
                    info.root_file == "src/main.rs" || info.root_file.ends_with("/src/main.rs");
                if is_lib {
                    primary_src_crates.insert(info.src_dir.clone(), id as u32);
                } else if is_main {
                    primary_src_crates
                        .entry(info.src_dir.clone())
                        .or_insert(id as u32);
                }
            }
        }
        for &file in &rust_files {
            if graph.instances.contains_key(file) {
                continue;
            }
            let src_dir = if let Some(rest_idx) = file.rfind("/src/") {
                file[..rest_idx + 4].to_string()
            } else if file.starts_with("src/") {
                "src".to_string()
            } else {
                continue;
            };
            let rel = if src_dir == "src" {
                file.strip_prefix("src/").unwrap_or(file)
            } else {
                file.strip_prefix(&format!("{src_dir}/")).unwrap_or(file)
            };
            // Unclaimed files under `<src_dir>/bin/<stem>/...` belong to that
            // binary's crate root `<src_dir>/bin/<stem>.rs` (if present), not
            // to `lib.rs`.
            let (crate_id, path_rel) = if let Some(bin_rest) = rel.strip_prefix("bin/") {
                if let Some((stem, sub_rel)) = bin_rest.split_once('/') {
                    let bin_flat = format!("{src_dir}/bin/{stem}.rs");
                    let bin_mod = format!("{src_dir}/bin/{stem}/main.rs");
                    if let Some(&id) = graph
                        .crate_id_by_root
                        .get(&bin_flat)
                        .or_else(|| graph.crate_id_by_root.get(&bin_mod))
                    {
                        (Some(id), sub_rel)
                    } else {
                        (None, rel)
                    }
                } else {
                    (None, rel)
                }
            } else {
                (None, rel)
            };
            let crate_id = match crate_id
                .or_else(|| primary_src_crates.get(&src_dir).copied())
                .or_else(|| graph.fallback_src_crates.get(&src_dir).copied())
            {
                Some(id) => id,
                None => {
                    let id = graph.crate_roots.len() as u32;
                    graph.crate_roots.push(CrateRootInfo {
                        root_file: String::new(),
                        src_dir: src_dir.clone(),
                    });
                    graph.fallback_src_crates.insert(src_dir.clone(), id);
                    id
                }
            };
            let rel_mod = path_rel
                .strip_suffix("/mod.rs")
                .or_else(|| path_rel.strip_suffix(".rs"))
                .unwrap_or(path_rel);
            let path: Vec<String> = rel_mod
                .split('/')
                .filter(|s| !s.is_empty())
                .map(String::from)
                .collect();
            let key = (crate_id, path.clone());
            if !graph.ambiguous_mod_paths.contains(&key) {
                match graph.crate_module_map.get(&key) {
                    Some(existing) if existing != file => {
                        graph.crate_module_map.remove(&key);
                        graph.ambiguous_mod_paths.insert(key);
                    }
                    Some(_) => {}
                    None => {
                        graph.crate_module_map.insert(key, file.to_string());
                    }
                }
            }
            graph
                .instances
                .entry(file.to_string())
                .or_default()
                .push(ModuleInstance {
                    crate_id,
                    path,
                    via_path_attr: false,
                    base_dir: Self::child_dir_for_file(file, false, false),
                    parent_file: None,
                });
        }

        // Intern per-file sorted crate_id sets for O(1) candidate view keys & crate overlap.
        let mut set_intern: BTreeMap<Vec<u32>, usize> = BTreeMap::new();
        for (file, insts) in graph.instances.as_mut_untracked() {
            insts.sort_by(|a, b| {
                a.crate_id
                    .cmp(&b.crate_id)
                    .then_with(|| a.path.cmp(&b.path))
            });
            let mut ids: Vec<u32> = insts.iter().map(|i| i.crate_id).collect();
            ids.sort_unstable();
            ids.dedup();
            let set_id = *set_intern.entry(ids.clone()).or_insert_with(|| {
                graph.crate_sets.push(ids);
                graph.crate_sets.len() - 1
            });
            graph.crate_set_of.insert(file.clone(), set_id);
        }

        graph
    }

    pub(super) fn is_unowned(&self, file: &str) -> bool {
        self.crate_set_of.get(file).is_none()
    }

    pub(super) fn crate_view_key(&self, file: &str) -> String {
        match self.crate_set_of.get(file) {
            Some(id) => format!("crate-set:{id}"),
            None => "crate-set:unowned".to_string(),
        }
    }

    pub(super) fn shares_crate_or_unowned(&self, caller: &str, callee: &str) -> bool {
        let Some(&callee_set_id) = self.crate_set_of.get(callee) else {
            return true;
        };
        let Some(&caller_set_id) = self.crate_set_of.get(caller) else {
            return false;
        };
        if callee_set_id == caller_set_id {
            return true;
        }
        let caller_ids = &self.crate_sets[caller_set_id];
        let callee_ids = &self.crate_sets[callee_set_id];
        caller_ids.iter().any(|id| callee_ids.contains(id))
    }

    pub(super) fn crate_roots_of(&self, file: &str) -> Vec<String> {
        let Some(insts) = self.instances.get(file) else {
            return Vec::new();
        };
        let mut roots: Vec<String> = insts
            .iter()
            .filter_map(|inst| {
                let root = &self.crate_roots[inst.crate_id as usize].root_file;
                (!root.is_empty()).then(|| root.clone())
            })
            .collect();
        roots.sort();
        roots.dedup();
        roots
    }

    pub(super) fn crate_src_dirs_of(&self, file: &str) -> Vec<String> {
        let Some(insts) = self.instances.get(file) else {
            return vec!["src".to_string()];
        };
        let mut dirs: Vec<String> = insts
            .iter()
            .map(|inst| self.crate_roots[inst.crate_id as usize].src_dir.clone())
            .collect();
        dirs.sort();
        dirs.dedup();
        if dirs.is_empty() {
            vec!["src".to_string()]
        } else {
            dirs
        }
    }

    pub(super) fn parent_files_of(&self, file: &str) -> Vec<String> {
        let Some(insts) = self.instances.get(file) else {
            return Vec::new();
        };
        let mut parents: Vec<String> = insts
            .iter()
            .filter_map(|inst| inst.parent_file.clone())
            .collect();
        parents.sort();
        parents.dedup();
        parents
    }

    pub(super) fn is_mod_base_root(&self, file: &str) -> bool {
        self.crate_id_by_root.contains_key(file)
            || self
                .instances
                .get(file)
                .is_some_and(|insts| insts.iter().any(|i| i.via_path_attr))
    }

    pub(super) fn is_path_attr_child(&self, child: &str, parent: &str) -> bool {
        self.instances.get(child).is_some_and(|insts| {
            insts
                .iter()
                .any(|i| i.via_path_attr && i.parent_file.as_deref() == Some(parent))
        })
    }

    pub(super) fn child_base_dirs(&self, file: &str, include_parent_fallback: bool) -> Vec<String> {
        let mut dirs = Vec::new();
        if let Some(insts) = self.instances.get(file) {
            for inst in insts {
                if !dirs.contains(&inst.base_dir) {
                    dirs.push(inst.base_dir.clone());
                }
            }
        }
        if dirs.is_empty() {
            let via_root = self.crate_id_by_root.contains_key(file);
            dirs.push(Self::child_dir_for_file(file, via_root, false));
        }
        if include_parent_fallback {
            let parent = Self::dir_of(file);
            if !dirs.contains(&parent) {
                dirs.push(parent);
            }
            let stem = Self::file_stem(file);
            if !matches!(stem, "mod" | "lib" | "main") && !stem.is_empty() {
                let sub = Self::join_dir(&Self::dir_of(file), stem);
                if !dirs.contains(&sub) {
                    dirs.push(sub);
                }
            }
        }
        dirs
    }

    pub(super) fn is_owned_by_disjoint_crate(&self, caller: &str, candidate: &str) -> bool {
        let Some(&cand_set_id) = self.crate_set_of.get(candidate) else {
            return false;
        };
        let Some(&caller_set_id) = self.crate_set_of.get(caller) else {
            return true;
        };
        if cand_set_id == caller_set_id {
            return false;
        }
        let caller_ids = &self.crate_sets[caller_set_id];
        let cand_ids = &self.crate_sets[cand_set_id];
        !caller_ids.iter().any(|id| cand_ids.contains(id))
    }

    fn resolve_in_crate_map(
        &self,
        crate_id: u32,
        full_path: Vec<String>,
    ) -> Option<(String, Vec<String>)> {
        if let Some(file) = self.crate_module_map.get(&(crate_id, full_path.clone())) {
            return Some((file.clone(), Vec::new()));
        }
        self.inline_module_map.get(&(crate_id, full_path)).cloned()
    }

    pub(super) fn resolve_crate_path(
        &self,
        file: &str,
        segments: &[&str],
    ) -> Vec<(String, Vec<String>)> {
        let Some(insts) = self.instances.get(file) else {
            return Vec::new();
        };
        let full: Vec<String> = segments.iter().map(|s| (*s).to_string()).collect();
        let mut out = Vec::new();
        let mut seen_crates = BTreeSet::new();
        for inst in insts {
            if !seen_crates.insert(inst.crate_id) {
                continue;
            }
            if let Some(hit) = self.resolve_in_crate_map(inst.crate_id, full.clone()) {
                if !out.contains(&hit) {
                    out.push(hit);
                }
            }
        }
        out
    }

    pub(super) fn resolve_from_crate_root_file(
        &self,
        root_file: &str,
        segments: &[&str],
    ) -> Option<(String, Vec<String>)> {
        let crate_id = self.crate_id_by_root.get(root_file).copied()?;
        let full: Vec<String> = segments.iter().map(|s| (*s).to_string()).collect();
        self.resolve_in_crate_map(crate_id, full)
    }

    pub(super) fn resolve_rel_path(
        &self,
        file: &str,
        hops: usize,
        segments: &[&str],
    ) -> Vec<(String, Vec<String>)> {
        self.resolve_rel_path_from(file, &[], hops, segments)
    }

    pub(super) fn resolve_rel_path_from(
        &self,
        file: &str,
        inline_chain: &[String],
        hops: usize,
        segments: &[&str],
    ) -> Vec<(String, Vec<String>)> {
        let Some(insts) = self.instances.get(file) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for inst in insts {
            let full_len = inst.path.len() + inline_chain.len();
            if hops > full_len {
                continue;
            }
            let keep = full_len - hops;
            let mut target: Vec<String> = inst
                .path
                .iter()
                .chain(inline_chain.iter())
                .take(keep)
                .cloned()
                .collect();
            target.extend(segments.iter().map(|s| (*s).to_string()));
            if let Some(hit) = self.resolve_in_crate_map(inst.crate_id, target) {
                if !out.contains(&hit) {
                    out.push(hit);
                }
            }
        }
        out
    }

    pub(super) fn resolve_self_path(
        &self,
        file: &str,
        segments: &[&str],
    ) -> Vec<(String, Vec<String>)> {
        self.resolve_rel_path_from(file, &[], 0, segments)
    }

    pub(super) fn resolve_self_path_from(
        &self,
        file: &str,
        inline_chain: &[String],
        segments: &[&str],
    ) -> Vec<(String, Vec<String>)> {
        self.resolve_rel_path_from(file, inline_chain, 0, segments)
    }

    fn resolve_in_path_for_instance(
        &self,
        crate_id: u32,
        decl_path: &[String],
        in_path: &str,
    ) -> Option<Vec<String>> {
        if in_path == "crate" {
            return Some(Vec::new());
        }
        if let Some(tail) = in_path.strip_prefix("crate::") {
            let p: Vec<String> = tail.split("::").map(String::from).collect();
            if self.crate_module_map.contains_key(&(crate_id, p.clone()))
                || self.inline_module_map.contains_key(&(crate_id, p.clone()))
            {
                return Some(p);
            }
            return None;
        }
        if in_path == "self" {
            return Some(decl_path.to_vec());
        }
        if let Some(tail) = in_path.strip_prefix("self::") {
            let mut p = decl_path.to_vec();
            p.extend(tail.split("::").map(String::from));
            if self.crate_module_map.contains_key(&(crate_id, p.clone()))
                || self.inline_module_map.contains_key(&(crate_id, p.clone()))
            {
                return Some(p);
            }
            return None;
        }
        if in_path == "super" || in_path.starts_with("super::") {
            let mut hops = 0usize;
            let mut rest = in_path;
            while let Some(next) = rest.strip_prefix("super::") {
                hops += 1;
                rest = next;
            }
            let tail: Vec<&str> = if rest == "super" {
                hops += 1;
                Vec::new()
            } else {
                rest.split("::").collect()
            };
            if hops > decl_path.len() {
                return None;
            }
            let mut p = decl_path[..decl_path.len() - hops].to_vec();
            p.extend(tail.into_iter().map(String::from));
            if p.is_empty()
                || self.crate_module_map.contains_key(&(crate_id, p.clone()))
                || self.inline_module_map.contains_key(&(crate_id, p.clone()))
            {
                return Some(p);
            }
            return None;
        }
        // Uniform path (`pub(in a::b)`): relative to decl's module or crate root.
        let segs: Vec<String> = in_path.split("::").map(String::from).collect();
        let mut from_decl = decl_path.to_vec();
        from_decl.extend(segs.iter().cloned());
        if self
            .crate_module_map
            .contains_key(&(crate_id, from_decl.clone()))
            || self
                .inline_module_map
                .contains_key(&(crate_id, from_decl.clone()))
        {
            return Some(from_decl);
        }
        if self
            .crate_module_map
            .contains_key(&(crate_id, segs.clone()))
            || self
                .inline_module_map
                .contains_key(&(crate_id, segs.clone()))
        {
            return Some(segs);
        }
        None
    }

    /// Whether `vis` at `file` resolves cleanly (no ambiguous `pub(super)` parent
    /// module and `pub(in path)` names at least one module in an owning crate).
    pub(super) fn vis_anchors_valid(&self, file: &str, vis: &RustVis) -> bool {
        match vis {
            RustVis::Public | RustVis::Crate | RustVis::Unknown => true,
            RustVis::SelfOnly | RustVis::Private => false,
            RustVis::Super => {
                if self.parent_files_of(file).len() > 1 {
                    return false;
                }
                let Some(insts) = self.instances.get(file).filter(|v| !v.is_empty()) else {
                    return false;
                };
                !insts.iter().any(|inst| {
                    !inst.path.is_empty()
                        && self
                            .ambiguous_mod_paths
                            .contains(&(inst.crate_id, inst.path[..inst.path.len() - 1].to_vec()))
                })
            }
            RustVis::In(path) => {
                let Some(insts) = self.instances.get(file).filter(|v| !v.is_empty()) else {
                    return false;
                };
                insts.iter().any(|inst| {
                    self.resolve_in_path_for_instance(inst.crate_id, &inst.path, path)
                        .is_some()
                })
            }
        }
    }

    pub(super) fn check_vis(
        &self,
        caller_file: &str,
        caller_inline_chain: &[String],
        target_file: &str,
        target_inline_chain: &[String],
        vis: &RustVis,
        decl_label: &str,
    ) -> RustVisResult {
        if *vis == RustVis::Public {
            return RustVisResult::Visible;
        }

        let target_insts = self.instances.get(target_file);
        let caller_insts = self.instances.get(caller_file);

        // Same file with no indexed instances (e.g. standalone unowned script)
        if caller_file == target_file && target_insts.is_none() {
            return match vis {
                RustVis::Public | RustVis::Crate | RustVis::Unknown => RustVisResult::Visible,
                RustVis::SelfOnly | RustVis::Private => {
                    if caller_inline_chain.starts_with(target_inline_chain) {
                        RustVisResult::Visible
                    } else {
                        RustVisResult::Hidden {
                            reason: format!(
                                "{decl_label} has visibility {} in {target_file}, which is not visible from outside its module",
                                vis.label()
                            ),
                        }
                    }
                }
                RustVis::Super => {
                    let req = if target_inline_chain.is_empty() {
                        &[]
                    } else {
                        &target_inline_chain[..target_inline_chain.len() - 1]
                    };
                    if caller_inline_chain.starts_with(req) {
                        RustVisResult::Visible
                    } else {
                        RustVisResult::Hidden {
                            reason: format!(
                                "{decl_label} has visibility pub(super) in {target_file}, which is not visible from outside its parent module"
                            ),
                        }
                    }
                }
                RustVis::In(_) => RustVisResult::Visible,
            };
        }

        // Unowned callee (e.g. support file included via include! or outside all crates):
        // keep pub(crate) / restricted visible across crates, hide explicit private/super.
        let Some(target_insts) = target_insts.filter(|v| !v.is_empty()) else {
            return match vis {
                RustVis::Public | RustVis::Crate | RustVis::Unknown => RustVisResult::Visible,
                _ => RustVisResult::Hidden {
                    reason: format!(
                        "{decl_label} has visibility {} in {target_file}, which is not visible from {caller_file}",
                        vis.label()
                    ),
                },
            };
        };

        let Some(caller_insts) = caller_insts.filter(|v| !v.is_empty()) else {
            return RustVisResult::Hidden {
                reason: format!(
                    "{decl_label} has visibility {} in {target_file}, which is not visible from unowned {caller_file}",
                    vis.label()
                ),
            };
        };

        let mut shared_crate = false;
        for t_inst in target_insts {
            let mut t_full = t_inst.path.clone();
            t_full.extend(target_inline_chain.iter().cloned());

            let vis_root: Option<Vec<String>> = match vis {
                RustVis::Public => return RustVisResult::Visible,
                RustVis::Crate | RustVis::Unknown => Some(Vec::new()),
                RustVis::SelfOnly | RustVis::Private => Some(t_full.clone()),
                RustVis::Super => {
                    if t_full.is_empty() {
                        Some(Vec::new())
                    } else {
                        Some(t_full[..t_full.len() - 1].to_vec())
                    }
                }
                RustVis::In(path) => {
                    self.resolve_in_path_for_instance(t_inst.crate_id, &t_full, path)
                }
            };

            for c_inst in caller_insts {
                if c_inst.crate_id != t_inst.crate_id {
                    continue;
                }
                shared_crate = true;
                if let Some(root) = &vis_root {
                    let mut c_full = c_inst.path.clone();
                    c_full.extend(caller_inline_chain.iter().cloned());
                    if c_full.starts_with(root) {
                        return RustVisResult::Visible;
                    }
                }
            }
        }

        let caller_crates = self.crate_roots_of(caller_file).join(",");
        let target_crates = self.crate_roots_of(target_file).join(",");
        if !shared_crate {
            RustVisResult::Hidden {
                reason: format!(
                    "{decl_label} has visibility {} in {target_file} (crates [{target_crates}]), which is not visible from {caller_file} (crates [{caller_crates}])",
                    vis.label()
                ),
            }
        } else {
            RustVisResult::Hidden {
                reason: format!(
                    "{decl_label} has visibility {} in {target_file}, which is not visible from {caller_file}",
                    vis.label()
                ),
            }
        }
    }
}

/// What one pass over every Rust file's macro invocations reads: each file's glob
/// imports, and the answers already worked out.
pub(super) struct MacroPass<'a> {
    /// Every glob import of each file, as written (`dep`, `crate::prelude`).
    globs: BTreeMap<&'a str, Vec<&'a str>>,
    /// `((file, glob path), macro name)` -> whether the glob may bring a macro of
    /// that name into scope.
    memo: RefCell<BTreeMap<(String, String), bool>>,
    /// `(crate key, extern crate name, macro name)` -> whether a `#[macro_use]`
    /// of that crate may bring the macro in.
    extern_memo: RefCell<BTreeMap<(String, String, String), bool>>,
}

impl Resolver {
    /// The key of the crate `file` belongs to: the directory of its nearest
    /// manifest, or [`NO_MANIFEST`].
    pub(super) fn rust_crate_key(&self, file: &str) -> String {
        self.rust_crate_of_file
            .get(file)
            .cloned()
            .unwrap_or_else(|| rust_crate_key_in(&self.rust_manifest_crates, file))
    }

    /// The crate whose manifest names `package` as its package or library name.
    pub(super) fn rust_crate_key_of_package(&self, package: &str) -> Option<String> {
        let mut claimants = self
            .rust_manifest_crates
            .iter()
            .filter(|manifest| manifest.names.iter().any(|name| name == package));
        let first = claimants.next()?;
        // Two manifests that claim one name abstain, as the crate-root mapping does.
        claimants.next().is_none().then(|| first.dir.clone())
    }

    /// Decide, for every Rust file, which macro invocations declare nothing the
    /// index cannot see. It runs after every file, manifest and module glob is
    /// indexed, because whether a glob import may bring a macro into scope asks
    /// about other files and other crates.
    pub(super) fn apply_rust_macro_facts(&mut self, extractions: &[Extraction]) {
        let by_file: BTreeMap<&str, &Extraction> = extractions
            .iter()
            .filter(|ext| ext.language == "rust")
            .map(|ext| (ext.file_path.as_str(), ext))
            .collect();
        let pass = MacroPass {
            globs: by_file
                .iter()
                .map(|(file, ext)| {
                    let globs = ext
                        .imports
                        .iter()
                        .filter(|imp| {
                            imp.alias.as_deref() == Some(".")
                                && rust_mod_declaration_name(&imp.raw_import).is_none()
                        })
                        .map(|imp| imp.module_specifier.as_str())
                        .collect();
                    (*file, globs)
                })
                .collect(),
            memo: RefCell::new(BTreeMap::new()),
            extern_memo: RefCell::new(BTreeMap::new()),
        };
        let files: Vec<String> = self.rust_site_scope.keys().cloned().collect();
        for file in files {
            let Some(ext) = by_file.get(file.as_str()) else {
                continue;
            };
            let Some(mut scope) = self.rust_site_scope.remove(&file) else {
                continue;
            };
            scope.apply_macros(ext, &|scope, at, call| {
                self.rust_macro_call_is_silent(&pass, &file, scope, at, call)
            });
            self.rust_site_scope.insert(file, scope);
        }
    }

    /// Re-apply Rust macro silence facts for a single changed file using the
    /// already-indexed `rust_site_scope` glob specifiers across the corpus.
    pub(super) fn apply_rust_macro_facts_for_file(&mut self, ext: &Extraction) {
        if ext.language != "rust" {
            return;
        }
        let Some(mut scope) = self.rust_site_scope.remove(&ext.file_path) else {
            return;
        };
        let own_globs: Vec<String> = scope.globs.iter().map(|g| g.specifier.clone()).collect();
        let globs: BTreeMap<&str, Vec<&str>> = self
            .rust_site_scope
            .as_untracked()
            .iter()
            .map(|(file, fscope)| {
                (
                    file.as_str(),
                    fscope.globs.iter().map(|g| g.specifier.as_str()).collect(),
                )
            })
            .chain(std::iter::once((
                ext.file_path.as_str(),
                own_globs.iter().map(|s| s.as_str()).collect(),
            )))
            .collect();
        let pass = MacroPass {
            globs,
            memo: RefCell::new(BTreeMap::new()),
            extern_memo: RefCell::new(BTreeMap::new()),
        };
        scope.apply_macros(ext, &|scope, at, call| {
            self.rust_macro_call_is_silent(&pass, &ext.file_path, scope, at, call)
        });
        self.rust_site_scope.insert(ext.file_path.clone(), scope);
    }

    /// How deep a macro of the crate may invoke another before the walk gives
    /// up and reads the scope as unknown.
    const RUST_INERT_MACRO_DEPTH: usize = 4;

    /// Whether one statement or item macro invocation declares nothing the
    /// index cannot see: a std/log/tracing/anyhow macro that is the real one
    /// ([`Self::rust_macro_is_silent`]), or a `macro_rules!` of this crate that
    /// declares nothing whatever it is handed
    /// ([`Self::rust_crate_macro_is_inert`]) and is handed tokens that declare
    /// nothing either.
    fn rust_macro_call_is_silent(
        &self,
        pass: &MacroPass<'_>,
        file: &str,
        scope: &RustFileScope,
        at: usize,
        call: &devmap_extract::model::RustMacroCall,
    ) -> bool {
        if self.rust_macro_is_silent(pass, file, scope, at, call.start, &call.name) {
            return true;
        }
        let Some(handed) = call.plain_arguments.as_ref() else {
            return false;
        };
        self.rust_crate_macro_is_inert(pass, file, scope, at, call.start, &call.name, 0)
            && handed.iter().all(|inner| {
                self.rust_inner_macro_is_silent(pass, file, scope, at, call.start, inner, 1)
            })
    }

    /// A macro invoked inside another macro's tokens, by bare name: it is
    /// looked up where the outer invocation is written.
    #[allow(clippy::too_many_arguments)]
    fn rust_inner_macro_is_silent(
        &self,
        pass: &MacroPass<'_>,
        file: &str,
        scope: &RustFileScope,
        at: usize,
        pos: usize,
        name: &str,
        depth: usize,
    ) -> bool {
        self.rust_macro_is_silent(pass, file, scope, at, pos, name)
            || rust_builtin_expression_macro(name, |n| {
                self.rust_macro_name_is_the_preludes(pass, file, scope, at, pos, n)
            })
            || self.rust_crate_macro_is_inert(pass, file, scope, at, pos, name, depth)
    }

    /// Whether the bare `name`, invoked in scope `at` of `file`, is a
    /// `macro_rules!` of this crate that cannot declare a name by itself.
    ///
    /// Every definition of the name in the crate must be inert, since which one
    /// is in textual scope is not followed. Nothing else may be what the name
    /// means at the invocation: no `use` of the crate binds it (but `use
    /// crate::name;`, the same macro once exported), no `#[macro_use]` crate
    /// and no glob import visible at the invocation may bring it, and it is
    /// not a name the std/log/anyhow list owns. Every macro its definitions
    /// invoke must be silent at the invocation too, to a fixed depth.
    #[allow(clippy::too_many_arguments)]
    fn rust_crate_macro_is_inert(
        &self,
        pass: &MacroPass<'_>,
        file: &str,
        scope: &RustFileScope,
        at: usize,
        pos: usize,
        name: &str,
        depth: usize,
    ) -> bool {
        if depth >= Self::RUST_INERT_MACRO_DEPTH
            || name.contains("::")
            || macro_providers(name).is_some()
        {
            return false;
        }
        let crate_key = self.rust_crate_key(file);
        let Some(env) = self
            .rust_crate_macros
            .get(&crate_key)
            .filter(|env| env.complete && !env.macro_use)
        else {
            return false;
        };
        let Some(invokes) = env.inert.get(name) else {
            return false;
        };
        if env.use_bound.contains(name) {
            return false;
        }
        for item in env.externs.iter().filter(|item| item.macro_use) {
            if self.rust_extern_may_publish(pass, &crate_key, env, &item.name, name) {
                return false;
            }
        }
        if !scope.named_import_in_chain(name, at, pos) {
            for specifier in scope.visible_globs(at) {
                if self.rust_glob_brings(pass, file, specifier, name) {
                    return false;
                }
            }
        }
        invokes.iter().all(|inner| {
            self.rust_inner_macro_is_silent(pass, file, scope, at, pos, inner, depth + 1)
        })
    }

    /// Whether the bare macro `name`, invoked in scope `at`, can only be the
    /// one the std prelude has under that name: the crate defines and imports
    /// none of the name, has the std prelude, and no `#[macro_use]` crate or
    /// visible glob may bring one.
    fn rust_macro_name_is_the_preludes(
        &self,
        pass: &MacroPass<'_>,
        file: &str,
        scope: &RustFileScope,
        at: usize,
        pos: usize,
        name: &str,
    ) -> bool {
        let crate_key = self.rust_crate_key(file);
        let Some(env) = self
            .rust_crate_macros
            .get(&crate_key)
            .filter(|env| env.complete && !env.macro_use)
        else {
            return false;
        };
        if env.no_std
            || env.no_implicit_prelude
            || env.defined.contains(name)
            || env.use_bound.contains(name)
        {
            return false;
        }
        for item in env.externs.iter().filter(|item| item.macro_use) {
            if self.rust_extern_may_publish(pass, &crate_key, env, &item.name, name) {
                return false;
            }
        }
        if !scope.named_import_in_chain(name, at, pos) {
            for specifier in scope.visible_globs(at) {
                if self.rust_glob_brings(pass, file, specifier, name) {
                    return false;
                }
            }
        }
        true
    }

    /// Whether the macro invoked as `path` in scope `at` of `file` is the real
    /// std/log/tracing/anyhow macro and emits nothing the index cannot see.
    /// Nothing may rebind its name or its path root: not a `macro_rules!` or a
    /// `use` of the crate, not an `extern crate` item or a manifest name that is
    /// another crate, not a `#[macro_use]` crate that may export it, and not a glob
    /// import visible at the call that may bring it in.
    fn rust_macro_is_silent(
        &self,
        pass: &MacroPass<'_>,
        file: &str,
        scope: &RustFileScope,
        at: usize,
        pos: usize,
        path: &str,
    ) -> bool {
        let crate_key = self.rust_crate_key(file);
        let Some(env) = self
            .rust_crate_macros
            .get(&crate_key)
            .filter(|env| env.complete && !env.macro_use)
        else {
            return false;
        };
        let mut segments: Vec<&str> = path.split("::").map(str::trim).collect();
        let Some(name) = segments.pop() else {
            return false;
        };
        if macro_providers(name).is_none() {
            return false;
        }
        let root = match segments.as_slice() {
            [] => None,
            [root] => Some(*root),
            _ => return false,
        };
        if root.is_some_and(|root| !env.root_owns_macro(name, root)) {
            return false;
        }
        // With no extern prelude a root is only what an `extern crate` item binds.
        if env.no_implicit_prelude
            && root.is_some_and(|root| {
                !env.externs
                    .iter()
                    .any(|item| item.alias.as_deref().unwrap_or(&item.name) == root)
            })
        {
            return false;
        }
        if env.defined.contains(name) || env.rebound.contains(name) {
            return false;
        }
        for item in env.externs.iter().filter(|item| item.macro_use) {
            if self.rust_extern_may_publish(pass, &crate_key, env, &item.name, name) {
                return false;
            }
        }
        // A pathed call never looks the bare name up, and a glob that brings a
        // module or crate named like its root is E0659 against the extern prelude
        // (confirmed with rustc 1.99.1, block globs too), so a glob cannot rebind
        // it; the module doc lists the other two cases that never ask.
        if root.is_none() && !env.prelude_binds(name) && !scope.named_import_in_chain(name, at, pos)
        {
            for specifier in scope.visible_globs(at) {
                if self.rust_glob_brings(pass, file, specifier, name) {
                    return false;
                }
            }
        }
        true
    }

    /// Whether `#[macro_use] extern crate original;` may bring a macro named
    /// `name` into scope: unless the crate is std, the crate that owns the macro,
    /// or an indexed crate that provably exports nothing of that name.
    fn rust_extern_may_publish(
        &self,
        pass: &MacroPass<'_>,
        crate_key: &str,
        env: &CrateMacros,
        original: &str,
        name: &str,
    ) -> bool {
        let memo_key = (
            crate_key.to_string(),
            original.to_string(),
            name.to_string(),
        );
        if let Some(known) = pass.extern_memo.borrow().get(&memo_key) {
            return *known;
        }
        let answer = self.rust_extern_may_publish_in(pass, env, original, name);
        pass.extern_memo.borrow_mut().insert(memo_key, answer);
        answer
    }

    fn rust_extern_may_publish_in(
        &self,
        pass: &MacroPass<'_>,
        env: &CrateMacros,
        original: &str,
        name: &str,
    ) -> bool {
        for package in env.extern_packages(original) {
            let Some(package) = package else {
                return true;
            };
            if matches!(package.as_str(), "std" | "core" | "alloc")
                || macro_owned_by(name, &package)
            {
                continue;
            }
            let Some(key) = self.rust_crate_key_of_package(&package) else {
                return true;
            };
            if self.rust_crate_may_publish(pass, &key, name, &mut BTreeSet::new()) {
                return true;
            }
        }
        false
    }

    /// Whether the glob import of `specifier` written in `file` may bring a macro
    /// named `name` into scope (a glob of a crate that owns it brings the real one).
    fn rust_glob_brings(
        &self,
        pass: &MacroPass<'_>,
        file: &str,
        specifier: &str,
        name: &str,
    ) -> bool {
        let key = (format!("{file}\0{specifier}"), name.to_string());
        if let Some(known) = pass.memo.borrow().get(&key) {
            return *known;
        }
        let answer = self.rust_glob_brings_in(pass, file, specifier, name, &mut BTreeSet::new());
        pass.memo.borrow_mut().insert(key, answer);
        answer
    }

    /// The walk behind [`Self::rust_glob_brings`]. A glob that names a module of
    /// this crate may bring what that module's own globs bring (public or not: a
    /// descendant sees both); one that names another indexed crate, what that crate
    /// exports; one from std/core/alloc nothing but std; one from a crate that is
    /// not indexed only the macros its owner defines. Whatever the index cannot
    /// follow may bring anything.
    fn rust_glob_brings_in(
        &self,
        pass: &MacroPass<'_>,
        file: &str,
        specifier: &str,
        name: &str,
        seen: &mut BTreeSet<(String, String)>,
    ) -> bool {
        if !seen.insert((file.to_string(), specifier.to_string())) {
            return false;
        }
        let key = self.rust_crate_key(file);
        let Some(env) = self.rust_crate_macros.get(&key) else {
            return true;
        };
        let root = specifier
            .trim_start_matches("::")
            .split("::")
            .next()
            .unwrap_or("");
        let std_only = env
            .root_packages(root)
            .iter()
            .all(|package| matches!(package.as_deref(), Some("std" | "core" | "alloc")));
        if std_only {
            return false;
        }
        match self
            .resolve_import_path(file, "rust", specifier)
            .map(ResolvedImportTarget::into_path)
        {
            Some(target) => {
                let target_key = self.rust_crate_key(&target);
                if target_key == key {
                    pass.globs.get(target.as_str()).is_some_and(|globs| {
                        globs
                            .iter()
                            .any(|next| self.rust_glob_brings_in(pass, &target, next, name, seen))
                    })
                } else {
                    self.rust_crate_may_publish(pass, &target_key, name, seen)
                }
            }
            None => {
                matches!(root, "crate" | "self" | "super")
                    || env.shadowed_roots.contains(root)
                    || !env.root_owns_macro(name, root)
            }
        }
    }

    /// Whether the crate `key` may export a macro named `name`: it defines or
    /// re-exports a name that is that, or a `pub use path::*` of it may.
    fn rust_crate_may_publish(
        &self,
        pass: &MacroPass<'_>,
        key: &str,
        name: &str,
        seen: &mut BTreeSet<(String, String)>,
    ) -> bool {
        let Some(env) = self.rust_crate_macros.get(key) else {
            return true;
        };
        if !env.complete
            || !env.parse_gaps.is_empty()
            || env.defined.contains(name)
            || env.exported_names.contains(name)
        {
            return true;
        }
        env.glob_reexports
            .iter()
            .any(|(file, specifier)| self.rust_glob_brings_in(pass, file, specifier, name, seen))
    }
}

/// One visibility constraint along a restricted Rust re-export path.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
pub(super) struct RustVisConstraint {
    pub(super) anchor_file: String,
    pub(super) vis: RustVis,
}

/// Restricted Rust re-export terminal and all visibility constraints along its
/// chain (`pub(crate) use`, `pub(super) use`, `pub(in path) use`, plus demoted
/// `pub use` hops over restricted declarations).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(super) struct RustRestrictedHop {
    pub(super) terminal_file: String,
    pub(super) terminal_name: String,
    pub(super) constraints: Vec<RustVisConstraint>,
}

/// One `pub(…) use target::*;` directive recorded for module-path walks.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
pub(super) struct RustRestrictedGlobTarget {
    pub(super) target: String,
    pub(super) anchor_file: String,
    pub(super) vis: RustVis,
}

/// Outputs of expanding restricted Rust re-exports.
pub(super) struct RustRestrictedMaps {
    pub(super) hops: BTreeMap<String, RustRestrictedHop>,
    pub(super) module_globs: BTreeMap<String, Vec<RustRestrictedGlobTarget>>,
    pub(super) collisions: BTreeSet<String>,
    pub(super) cutoff: Option<ReexportGlobCutoff>,
}

struct RustNamedUse {
    file: String,
    local: String,
    target: String,
    source_name: String,
    vis: RustVis,
}

struct RustGlobUse {
    file: String,
    target: String,
    vis: RustVis,
}

enum RustExplicitSlot {
    Unresolved,
    Unique(RustRestrictedHop),
    Poison,
}

fn merge_constraints(
    mut base: Vec<RustVisConstraint>,
    extra: RustVisConstraint,
) -> Vec<RustVisConstraint> {
    if extra.vis != RustVis::Public {
        base.push(extra);
    }
    base.sort();
    base.dedup();
    base
}

impl Resolver {
    /// Parse a restricted `use` modifier (`pub(crate)`, `pub(super)`,
    /// `pub(in path)`). `pub`, private `use`, and `pub(self)` return `None`.
    pub(super) fn rust_use_restriction(raw: &str) -> Option<RustVis> {
        let mut text = raw.trim_start();
        while text.starts_with('#') || text.starts_with("//") {
            let line_end = text.find('\n')?;
            text = text[line_end + 1..].trim_start();
        }
        let after_pub = text.strip_prefix("pub")?.trim_start();
        if !after_pub.starts_with('(') {
            return None;
        }
        let close = after_pub.find(')')?;
        let inner = after_pub[1..close].trim();
        let rest = after_pub[close + 1..].trim_start();
        if !rest.starts_with("use ") && !rest.starts_with("use\t") && !rest.starts_with("use\n") {
            return None;
        }
        let vis = RustVis::from_restricted_text(&format!("pub({inner})"));
        match vis {
            RustVis::Crate | RustVis::Super | RustVis::In(_) => Some(vis),
            _ => None,
        }
    }

    /// `<file>::<local>` for every name an explicit `pub(crate)`, `pub(super)`
    /// or `pub(in path)` `use` binds, whether or not its module is indexed or
    /// its visibility resolves.
    pub(super) fn collect_rust_restricted_claims(extractions: &[Extraction]) -> BTreeSet<String> {
        let mut claimed = BTreeSet::new();
        for ext in extractions
            .iter()
            .filter(|ext| LangFamily::from_lang(&ext.language) == LangFamily::Rust)
        {
            for imp in &ext.imports {
                if Self::rust_use_restriction(&imp.raw_import).is_none()
                    || imp.alias.as_deref() == Some(".")
                {
                    continue;
                }
                for (index, source_name) in imp.imported_names.iter().enumerate() {
                    if source_name.is_empty() || source_name == "*" {
                        continue;
                    }
                    claimed.insert(format!(
                        "{}::{}",
                        ext.file_path,
                        Self::rust_imported_local(imp, index, source_name)
                    ));
                }
            }
        }
        claimed
    }

    /// Whether `key` (`<file>::<local>`) is claimed by a restricted explicit
    /// `use`, which collides with any glob over the same identifier.
    pub(super) fn glob_name_collides(claims: &deps::TrackedSet<String>, key: &str) -> bool {
        claims.contains(key)
    }

    fn rust_imported_local<'a>(
        imp: &'a ExtractedImport,
        index: usize,
        source_name: &'a String,
    ) -> &'a String {
        imp.local_names
            .get(index)
            .filter(|local| !local.is_empty())
            .unwrap_or(source_name)
    }

    /// Root-module visibility of a file-level Rust item `name` in `file`.
    pub(super) fn rust_root_item_vis(&self, file: &str, name: &str) -> Option<RustVis> {
        if !self.rust_declared_file_level(file, name) {
            return None;
        }
        let symbol = self.qualified_for(file, name);
        let scope = self.rust_site_scope.get(file);
        if let Some(vis) = scope.and_then(|s| s.root_decl_vis(file, name)) {
            return Some(vis.clone());
        }
        if self
            .unexported_symbols
            .contains(&(file.to_string(), symbol))
            || self
                .unexported_symbols
                .contains(&(file.to_string(), name.to_string()))
        {
            return Some(RustVis::Private);
        }
        Some(RustVis::Public)
    }

    pub(super) fn rust_declared_file_level(&self, file: &str, name: &str) -> bool {
        let base = file.rsplit('/').next().unwrap_or(file);
        if name == base || self.symbol_kind_in(file, name) == Some(SymbolKind::File) {
            return false;
        }
        if let Some(scope) = self.rust_site_scope.get(file).filter(|s| s.is_known()) {
            return scope.root_decl(name).is_some();
        }
        self.symbol_kind_in(file, name).is_some() && self.declared_at_file_level(file, name)
    }

    /// Remove non-`Public` Rust terminals (plus methods / non-file-level
    /// items / `Private` / `SelfOnly` items) from `reexport_chains`, keeping
    /// restricted declarations in `rust_demoted_chains`.
    pub(super) fn demote_restricted_rust_chains(&mut self) {
        let mut kept = BTreeMap::new();
        let mut demoted = BTreeMap::new();
        for (key, terminal) in std::mem::take(self.reexport_chains.as_mut_untracked()) {
            let Some((file, name)) = terminal.rsplit_once("::") else {
                kept.insert(key, terminal);
                continue;
            };
            let is_rust = file.ends_with(".rs") || self.rust_site_scope.contains_key(file);
            if !is_rust {
                kept.insert(key, terminal);
                continue;
            }
            let Some(vis) = self.rust_root_item_vis(file, name) else {
                // Method, file container, or inline-mod-only item: never a glob/root re-export.
                continue;
            };
            match vis {
                RustVis::Public => {
                    kept.insert(key, terminal);
                }
                RustVis::Crate | RustVis::Super | RustVis::In(_) | RustVis::Unknown => {
                    demoted.insert(
                        key,
                        RustRestrictedHop {
                            terminal_file: file.to_string(),
                            terminal_name: name.to_string(),
                            constraints: vec![RustVisConstraint {
                                anchor_file: file.to_string(),
                                vis,
                            }],
                        },
                    );
                }
                RustVis::Private | RustVis::SelfOnly => {
                    // Never published outside its module by `pub use`.
                }
            }
        }
        self.reexport_chains.replace(kept);
        self.rust_demoted_chains.replace(demoted);
    }

    pub(super) fn merge_glob_cutoffs(
        public: Option<ReexportGlobCutoff>,
        restricted: Option<ReexportGlobCutoff>,
    ) -> Option<ReexportGlobCutoff> {
        match (public, restricted) {
            (Some(public), Some(restricted)) => Some(ReexportGlobCutoff {
                limit: public.limit,
                dropped_at_least: public
                    .dropped_at_least
                    .saturating_add(restricted.dropped_at_least),
            }),
            (public, restricted) => public.or(restricted),
        }
    }

    pub(super) fn compute_rust_restricted_reexports(
        &self,
        extractions: &[Extraction],
    ) -> RustRestrictedMaps {
        self.expand_rust_restricted(extractions, Self::REEXPORT_GLOB_MAX_HOPS)
    }

    fn expand_rust_restricted(
        &self,
        extractions: &[Extraction],
        max_hops: usize,
    ) -> RustRestrictedMaps {
        let (named, globs, explicit_root_locals) = self.rust_restricted_uses(extractions);
        let mut module_globs: BTreeMap<String, Vec<RustRestrictedGlobTarget>> = BTreeMap::new();
        for glob in &globs {
            module_globs
                .entry(glob.file.clone())
                .or_default()
                .push(RustRestrictedGlobTarget {
                    target: glob.target.clone(),
                    anchor_file: glob.file.clone(),
                    vis: glob.vis.clone(),
                });
        }
        let seed = self.rust_demoted_chains.as_untracked();
        let mut collisions = self.rust_glob_collisions.as_untracked().clone();
        let mut hops: BTreeMap<String, RustRestrictedHop> = seed.clone();
        if named.is_empty() && globs.is_empty() {
            return RustRestrictedMaps {
                hops,
                module_globs,
                collisions,
                cutoff: None,
            };
        }
        for _ in 0..Self::REEXPORT_CHAIN_MAX_DEPTH {
            let mut next = self.rust_restricted_round(
                &named,
                &globs,
                &explicit_root_locals,
                &hops,
                &mut collisions,
            );
            for (key, hop) in seed {
                match next.get(key) {
                    None => {
                        next.insert(key.clone(), hop.clone());
                    }
                    Some(round)
                        if (&round.terminal_file, &round.terminal_name)
                            != (&hop.terminal_file, &hop.terminal_name) =>
                    {
                        next.remove(key);
                    }
                    Some(_) => {}
                }
            }
            next.retain(|key, _| !collisions.contains(key));
            if next.len() > max_hops {
                return RustRestrictedMaps {
                    hops,
                    module_globs,
                    collisions,
                    cutoff: Some(ReexportGlobCutoff {
                        limit: max_hops,
                        dropped_at_least: next.len() - max_hops,
                    }),
                };
            }
            if next == hops {
                break;
            }
            hops = next;
        }
        RustRestrictedMaps {
            hops,
            module_globs,
            collisions,
            cutoff: None,
        }
    }

    fn rust_restricted_uses(
        &self,
        extractions: &[Extraction],
    ) -> (Vec<RustNamedUse>, Vec<RustGlobUse>, BTreeSet<String>) {
        let mut named = Vec::new();
        let mut globs = Vec::new();
        let mut explicit_root_locals = BTreeSet::new();
        for ext in extractions
            .iter()
            .filter(|ext| LangFamily::from_lang(&ext.language) == LangFamily::Rust)
        {
            let scope = self.rust_site_scope.get(&ext.file_path);
            for imp in &ext.imports {
                if scope.is_some_and(|s| s.is_known() && !s.is_root_scope_at(imp.span.start_byte)) {
                    continue;
                }
                if imp.alias.as_deref() != Some(".")
                    && rust_mod_declaration_name(&imp.raw_import).is_none()
                {
                    for (index, source_name) in imp.imported_names.iter().enumerate() {
                        if !source_name.is_empty() && source_name != "*" {
                            let local = Self::rust_imported_local(imp, index, source_name);
                            explicit_root_locals.insert(format!("{}::{local}", ext.file_path));
                        }
                    }
                }
                let Some(vis) = Self::rust_use_restriction(&imp.raw_import) else {
                    continue;
                };
                if !self
                    .rust_module_graph
                    .vis_anchors_valid(&ext.file_path, &vis)
                {
                    continue;
                }
                let resolved = self
                    .resolve_import_path(&ext.file_path, "rust", &imp.module_specifier)
                    .map(ResolvedImportTarget::into_path);
                if imp.alias.as_deref() == Some(".") {
                    if let Some(target) = resolved.filter(|target| target != &ext.file_path) {
                        globs.push(RustGlobUse {
                            file: ext.file_path.clone(),
                            target,
                            vis,
                        });
                    }
                    continue;
                }
                let target = resolved
                    .filter(|target| target != &ext.file_path)
                    .unwrap_or_default();
                for (index, source_name) in imp.imported_names.iter().enumerate() {
                    if source_name.is_empty() || source_name == "*" {
                        continue;
                    }
                    let local = Self::rust_imported_local(imp, index, source_name);
                    named.push(RustNamedUse {
                        file: ext.file_path.clone(),
                        local: local.clone(),
                        target: target.clone(),
                        source_name: source_name.clone(),
                        vis: vis.clone(),
                    });
                }
            }
        }
        (named, globs, explicit_root_locals)
    }

    fn rust_restricted_round(
        &self,
        named: &[RustNamedUse],
        globs: &[RustGlobUse],
        explicit_root_locals: &BTreeSet<String>,
        previous: &BTreeMap<String, RustRestrictedHop>,
        collisions: &mut BTreeSet<String>,
    ) -> BTreeMap<String, RustRestrictedHop> {
        let mut slots: BTreeMap<String, RustExplicitSlot> = BTreeMap::new();
        for use_ in named {
            let key = format!("{}::{}", use_.file, use_.local);
            let followed = if use_.target.is_empty() {
                None
            } else {
                self.rust_follow_published(&use_.file, &use_.target, &use_.source_name, previous)
            };
            let updated = match slots.get(&key) {
                Some(RustExplicitSlot::Poison) => RustExplicitSlot::Poison,
                None | Some(RustExplicitSlot::Unresolved) => match followed {
                    None => RustExplicitSlot::Unresolved,
                    Some((file, name, base_constraints)) => {
                        RustExplicitSlot::Unique(RustRestrictedHop {
                            terminal_file: file,
                            terminal_name: name,
                            constraints: merge_constraints(
                                base_constraints,
                                RustVisConstraint {
                                    anchor_file: use_.file.clone(),
                                    vis: use_.vis.clone(),
                                },
                            ),
                        })
                    }
                },
                Some(RustExplicitSlot::Unique(prior)) => match followed {
                    None => RustExplicitSlot::Poison,
                    Some((file, name, base_constraints)) => {
                        let hop = RustRestrictedHop {
                            terminal_file: file,
                            terminal_name: name,
                            constraints: merge_constraints(
                                base_constraints,
                                RustVisConstraint {
                                    anchor_file: use_.file.clone(),
                                    vis: use_.vis.clone(),
                                },
                            ),
                        };
                        if prior == &hop {
                            RustExplicitSlot::Unique(hop)
                        } else {
                            RustExplicitSlot::Poison
                        }
                    }
                },
            };
            slots.insert(key, updated);
        }

        let mut next = BTreeMap::new();
        let mut claimed: BTreeSet<String> = BTreeSet::new();
        for (key, slot) in slots {
            claimed.insert(key.clone());
            if let RustExplicitSlot::Unique(hop) = slot {
                next.insert(key, hop);
            }
        }

        let mut sources: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        let mut vis_of: BTreeMap<String, (String, RustVis)> = BTreeMap::new();
        for glob in globs {
            for name in self.rust_published_names(&glob.file, &glob.target, previous) {
                if self.rust_declared_file_level(&glob.file, &name) {
                    continue;
                }
                let key = format!("{}::{name}", glob.file);
                if Self::glob_name_collides(&self.rust_restricted_claims, &key) {
                    collisions.insert(key);
                    continue;
                }
                if claimed.contains(&key)
                    || next.contains_key(&key)
                    || explicit_root_locals.contains(&key)
                {
                    continue;
                }
                sources
                    .entry(key.clone())
                    .or_default()
                    .insert(glob.target.clone());
                vis_of
                    .entry(key)
                    .or_insert_with(|| (glob.file.clone(), glob.vis.clone()));
            }
        }
        for (key, targets) in sources {
            let Some(target) = (targets.len() == 1)
                .then(|| targets.iter().next())
                .flatten()
            else {
                continue;
            };
            let Some((viewer, name)) = key.rsplit_once("::") else {
                continue;
            };
            let Some((terminal_file, terminal_name, base_constraints)) =
                self.rust_follow_published(viewer, target, name, previous)
            else {
                continue;
            };
            let Some((anchor_file, vis)) = vis_of.get(&key).cloned() else {
                continue;
            };
            next.insert(
                key,
                RustRestrictedHop {
                    terminal_file,
                    terminal_name,
                    constraints: merge_constraints(
                        base_constraints,
                        RustVisConstraint { anchor_file, vis },
                    ),
                },
            );
        }
        next
    }

    fn rust_constraints_visible(
        &self,
        caller: &str,
        caller_chain: &[String],
        constraints: &[RustVisConstraint],
        decl_label: &str,
    ) -> RustVisResult {
        for c in constraints {
            if let RustVisResult::Hidden { reason } = self.rust_module_graph.check_vis(
                caller,
                caller_chain,
                &c.anchor_file,
                &[],
                &c.vis,
                decl_label,
            ) {
                return RustVisResult::Hidden { reason };
            }
        }
        RustVisResult::Visible
    }

    fn rust_follow_published(
        &self,
        viewer: &str,
        file: &str,
        name: &str,
        hops: &BTreeMap<String, RustRestrictedHop>,
    ) -> Option<(String, String, Vec<RustVisConstraint>)> {
        if let Some(vis) = self.rust_root_item_vis(file, name) {
            if matches!(vis, RustVis::Private | RustVis::SelfOnly) {
                return None;
            }
            if !matches!(
                self.rust_module_graph
                    .check_vis(viewer, &[], file, &[], &vis, name),
                RustVisResult::Visible
            ) {
                return None;
            }
            let constraints = if vis == RustVis::Public {
                Vec::new()
            } else {
                vec![RustVisConstraint {
                    anchor_file: file.to_string(),
                    vis,
                }]
            };
            return Some((file.to_string(), name.to_string(), constraints));
        }
        if let Some(terminal) = self.reexport_chains.get(&format!("{file}::{name}")) {
            return terminal
                .rsplit_once("::")
                .filter(|(terminal_file, terminal_name)| {
                    self.rust_declared_file_level(terminal_file, terminal_name)
                })
                .map(|(terminal_file, terminal_name)| {
                    (
                        terminal_file.to_string(),
                        terminal_name.to_string(),
                        Vec::new(),
                    )
                });
        }
        let hop = hops.get(&format!("{file}::{name}"))?;
        matches!(
            self.rust_constraints_visible(viewer, &[], &hop.constraints, name),
            RustVisResult::Visible
        )
        .then(|| {
            (
                hop.terminal_file.clone(),
                hop.terminal_name.clone(),
                hop.constraints.clone(),
            )
        })
    }

    fn rust_published_names(
        &self,
        viewer: &str,
        target: &str,
        hops: &BTreeMap<String, RustRestrictedHop>,
    ) -> BTreeSet<String> {
        let mut names = BTreeSet::new();
        if let Some(symbols) = self.file_symbols.get(target) {
            for name in symbols {
                if let Some(vis) = self.rust_root_item_vis(target, name) {
                    if !matches!(vis, RustVis::Private | RustVis::SelfOnly)
                        && matches!(
                            self.rust_module_graph
                                .check_vis(viewer, &[], target, &[], &vis, name),
                            RustVisResult::Visible
                        )
                    {
                        names.insert(name.clone());
                    }
                }
            }
        }
        let prefix = format!("{target}::");
        for (name, terminal) in Self::prefixed(self.reexport_chains.as_untracked(), &prefix) {
            if name.is_empty() || name.contains("::") || name == "*" {
                continue;
            }
            let importable =
                terminal
                    .rsplit_once("::")
                    .is_some_and(|(terminal_file, terminal_name)| {
                        self.rust_declared_file_level(terminal_file, terminal_name)
                    });
            if importable {
                names.insert(name.to_string());
            }
        }
        for (name, hop) in Self::prefixed(hops, &prefix) {
            if name.is_empty() || name.contains("::") {
                continue;
            }
            if matches!(
                self.rust_constraints_visible(viewer, &[], &hop.constraints, name),
                RustVisResult::Visible
            ) {
                names.insert(name.to_string());
            }
        }
        names
    }

    fn prefixed<'a, V>(
        map: &'a BTreeMap<String, V>,
        prefix: &'a str,
    ) -> impl Iterator<Item = (&'a str, &'a V)> + 'a {
        map.range::<str, _>((
            std::ops::Bound::Included(prefix),
            std::ops::Bound::Unbounded,
        ))
        .take_while(move |(key, _)| key.starts_with(prefix))
        .map(move |(key, value)| (&key[prefix.len()..], value))
    }

    pub(super) fn rust_caller_inline_chain(&self, caller: &str, site: Site) -> Vec<String> {
        self.rust_site_scope
            .get(caller)
            .map(|scope| scope.inline_chain_at(site.pos))
            .unwrap_or_default()
    }

    /// `(terminal_file, terminal_name)` of a restricted hop `caller` at `site`
    /// can access through `reexport_file::name`.
    pub(super) fn rust_restricted_terminal_at(
        &self,
        caller: &str,
        site: Site,
        reexport_file: &str,
        name: &str,
    ) -> Option<(String, String)> {
        let hop = self
            .rust_restricted_reexports
            .get(&format!("{reexport_file}::{name}"))?;
        let caller_chain = self.rust_caller_inline_chain(caller, site);
        matches!(
            self.rust_constraints_visible(
                caller,
                &caller_chain,
                &hop.constraints,
                &format!("{reexport_file}::{name}"),
            ),
            RustVisResult::Visible
        )
        .then(|| (hop.terminal_file.clone(), hop.terminal_name.clone()))
    }

    /// When a restricted hop exists at `reexport_file::name` but is hidden from
    /// `(caller, site)`, return the diagnostic reason.
    pub(super) fn rust_restricted_hidden_reason(
        &self,
        caller: &str,
        site: Site,
        reexport_file: &str,
        name: &str,
    ) -> Option<String> {
        let hop = self
            .rust_restricted_reexports
            .get(&format!("{reexport_file}::{name}"))?;
        let caller_chain = self.rust_caller_inline_chain(caller, site);
        match self.rust_constraints_visible(
            caller,
            &caller_chain,
            &hop.constraints,
            &format!("{reexport_file}::{name}"),
        ) {
            RustVisResult::Visible => None,
            RustVisResult::Hidden { reason } => Some(reason),
        }
    }

    /// Whether a restricted glob target `entry` in `glob_file` is visible from
    /// `caller` at `site`.
    pub(super) fn rust_restricted_glob_visible_to(
        &self,
        caller: &str,
        site: Site,
        entry: &RustRestrictedGlobTarget,
    ) -> bool {
        let caller_chain = self.rust_caller_inline_chain(caller, site);
        matches!(
            self.rust_module_graph.check_vis(
                caller,
                &caller_chain,
                &entry.anchor_file,
                &[],
                &entry.vis,
                &entry.target,
            ),
            RustVisResult::Visible
        )
    }
}
