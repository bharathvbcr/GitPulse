use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ExtractorId {
    TypeScript,
    Tsx,
    JavaScript,
    ArkTs,
    Python,
    Go,
    Rust,
    Java,
    CSharp,
    VbNet,
    Php,
    Ruby,
    C,
    Cpp,
    ObjC,
    Metal,
    Cuda,
    Swift,
    Kotlin,
    Scala,
    Dart,
    Svelte,
    Vue,
    Astro,
    Liquid,
    Pascal,
    Lua,
    Luau,
    R,
    Cfml,
    Cobol,
    Erlang,
    Solidity,
    Terraform,
    Nix,
    GenericTreeSitter,
}

impl ExtractorId {
    pub fn name(&self) -> &'static str {
        match self {
            ExtractorId::TypeScript => "typescript",
            ExtractorId::Tsx => "tsx",
            ExtractorId::JavaScript => "javascript",
            ExtractorId::ArkTs => "arkts",
            ExtractorId::Python => "python",
            ExtractorId::Go => "go",
            ExtractorId::Rust => "rust",
            ExtractorId::Java => "java",
            ExtractorId::CSharp => "csharp",
            ExtractorId::VbNet => "vbnet",
            ExtractorId::Php => "php",
            ExtractorId::Ruby => "ruby",
            ExtractorId::C => "c",
            ExtractorId::Cpp => "cpp",
            ExtractorId::ObjC => "objc",
            ExtractorId::Metal => "metal",
            ExtractorId::Cuda => "cuda",
            ExtractorId::Swift => "swift",
            ExtractorId::Kotlin => "kotlin",
            ExtractorId::Scala => "scala",
            ExtractorId::Dart => "dart",
            ExtractorId::Svelte => "svelte",
            ExtractorId::Vue => "vue",
            ExtractorId::Astro => "astro",
            ExtractorId::Liquid => "liquid",
            ExtractorId::Pascal => "pascal",
            ExtractorId::Lua => "lua",
            ExtractorId::Luau => "luau",
            ExtractorId::R => "r",
            ExtractorId::Cfml => "cfml",
            ExtractorId::Cobol => "cobol",
            ExtractorId::Erlang => "erlang",
            ExtractorId::Solidity => "solidity",
            ExtractorId::Terraform => "terraform",
            ExtractorId::Nix => "nix",
            ExtractorId::GenericTreeSitter => "generic",
        }
    }
}

/// One thing the extractor is able to observe in a language.
///
/// The discriminants are bit positions in [`Capabilities`]; they are part of no
/// serialized format and may be renumbered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Capability {
    /// The extractor produces `Extraction::calls` — invocations with a callee
    /// name. Without it, "nothing calls this symbol" is a statement about the
    /// extractor, not about the code.
    Calls = 1,
    /// The extractor produces `Extraction::imports` — module specifiers that
    /// become `EdgeKind::Imports`. Without it, "nothing imports this file" is
    /// likewise vacuous, which is what `unwired_candidates` reads.
    Imports = 2,
    /// The extractor produces `Extraction::references` — non-call uses.
    References = 4,
    /// The extractor produces `ReferenceKind::Heritage` — a supertype named in
    /// a declaration, which is what an `Extends`/`Implements` edge needs.
    Heritage = 8,
}

impl Capability {
    /// Every capability, in bit order. The single list the derivation test
    /// iterates, so a new variant cannot be added without the test covering it.
    pub const ALL: &'static [Capability] = &[
        Capability::Calls,
        Capability::Imports,
        Capability::References,
        Capability::Heritage,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Capability::Calls => "calls",
            Capability::Imports => "imports",
            Capability::References => "references",
            Capability::Heritage => "heritage",
        }
    }
}

/// What a language's extractor demonstrably produces.
///
/// A *derived* fact, not a remembered one. `CALL_EXTRACTION_LANGUAGES` — the
/// hand-written list this replaces — claimed in its own doc comment to be read
/// by a coverage report that did not exist, had zero production readers, and
/// was wrong by omission for 14 languages. The failure mode was structural: a
/// list nothing checks against behaviour rots the moment behaviour moves.
///
/// So the contract here is that every bit is pinned, in **both directions**,
/// against an observation over `testdata/capabilities/` — see
/// `tests/language_capabilities.rs`. A language that gains a `langcalls`
/// module and forgets the flag fails CI; so does a flag set for a language
/// that produces nothing.
///
/// Keyed on the **grammar**, not the language name: `detect_language` returns
/// `spec.grammar`, every dispatch site matches on it, and `Extraction::language`
/// stores it. ArkTS and TypeScript share `typescript`; Metal and C++ share
/// `cpp`. Two specs naming one grammar therefore must declare identical
/// capabilities, which `capabilities_agree_within_a_grammar` asserts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize)]
pub struct Capabilities(u8);

impl Capabilities {
    /// The extractor observes nothing for this language.
    ///
    /// Not the same as "this language has nothing to observe" — it is the
    /// fail-closed default, and the value that makes a blind spot say so.
    pub const NONE: Capabilities = Capabilities(0);

    pub const fn new(bits: u8) -> Capabilities {
        Capabilities(bits)
    }

    pub const fn contains(self, capability: Capability) -> bool {
        self.0 & (capability as u8) != 0
    }

    pub const fn is_none(self) -> bool {
        self.0 == 0
    }

    /// The capabilities this language has, in bit order. Used to report a
    /// blind spot by name rather than as a bare boolean.
    pub fn iter(self) -> impl Iterator<Item = Capability> {
        Capability::ALL
            .iter()
            .copied()
            .filter(move |cap| self.contains(*cap))
    }

    /// The capabilities this build lacks for the language, in bit order.
    ///
    /// The complement of [`Self::iter`], and the projection a *disclosure*
    /// wants: a reader deciding whether an empty answer is a fact or a hole
    /// needs the bits that are clear, not the ones that are set.
    pub fn missing(self) -> impl Iterator<Item = Capability> {
        Capability::ALL
            .iter()
            .copied()
            .filter(move |cap| !self.contains(*cap))
    }

    /// Every capability either side observes.
    ///
    /// Needed because one language *key* can cover extractions with different
    /// answers: `notebook` resolves per file through
    /// [`crate::model::Extraction::capabilities`], so a corpus with a Python
    /// notebook and an R notebook has one row and two capability sets behind it.
    /// The union is the honest aggregate — the row means "this build can observe
    /// X for files reported under this key", and it can, for some of them.
    pub const fn union(self, other: Capabilities) -> Capabilities {
        Capabilities(self.0 | other.0)
    }
}

/// `Capabilities::new(CALLS | REFERENCES)` — bare `u8` constants so the set
/// composes with `|` inside a `static` initializer, which a `BitOr` impl
/// cannot do on stable.
pub const CALLS: u8 = Capability::Calls as u8;
pub const IMPORTS: u8 = Capability::Imports as u8;
pub const REFERENCES: u8 = Capability::References as u8;
pub const HERITAGE: u8 = Capability::Heritage as u8;

/// What a file-level liveness question is asked *about* in this language.
///
/// "Nothing imports this file" is a finding in Python and a category error in
/// Markdown, and until this column existed the difference was decided by
/// [`crate::model::Extraction::grammar_read_this_file`] — a question about
/// which engine ran. That worked only by coincidence: prose is excluded from
/// `unwired_candidates` because no grammar reads it, so the day a YAML or JSON
/// grammar is linked, every `.md`-adjacent data file in every repository
/// becomes a delete-this suggestion again. Which engine ran and whether the
/// file can be stranded are different questions, and this is the second one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum LivenessUnit {
    /// One file is one module: another file can name it, so "nothing names it"
    /// is a question with an answer.
    Module,
    /// The directory is the unit the toolchain uses, and **this build resolves
    /// nothing at that level**. No statement an author could write names one
    /// `.tf` file, and no synthetic directory node stands in for it, so a
    /// per-file verdict is vacuous however the graph turns out.
    ///
    /// Go is deliberately *not* here even though a Go package is a directory,
    /// and the difference is that the resolver does emit a
    /// `package:<dir>/<pkg>` node for it: `unwired_candidates` reads that node
    /// back, so a file in an imported package is cleared and a package nothing
    /// imports is still reported. Marking Go `Directory` would blanket-exempt
    /// every Go file and delete that second finding, which
    /// `a_go_package_nothing_imports_is_still_a_candidate` refuses.
    Directory,
    /// Prose, data or configuration. It declares nothing that could be
    /// stranded, and nothing imports it because there is nothing to import.
    Data,
}

impl LivenessUnit {
    /// The wording a `NotCode` verdict carries for this unit.
    ///
    /// Only `Data` has one — the other two are not exclusions — so this
    /// returns `None` rather than a placeholder sentence for them.
    pub fn not_code_reason(self) -> Option<&'static str> {
        match self {
            LivenessUnit::Data => {
                Some("prose, data or configuration: it declares nothing that could be stranded")
            }
            LivenessUnit::Module | LivenessUnit::Directory => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LanguageSpec {
    pub name: &'static str,
    pub grammar: &'static str,
    pub extensions: &'static [&'static str],
    pub embedded: &'static [&'static str],
    pub extractor_id: ExtractorId,
    pub lsp_id: &'static str,
    pub viz_color: &'static str,
    /// What this language's extractor produces. See [`Capabilities`].
    ///
    /// Not compared against `testdata/golden/language_specs.json`: that frozen
    /// manifest records what *Python* declared, and Python declared nothing
    /// about capability. `FrozenLanguageSpec` names its five fields explicitly
    /// and the parity test compares field by field, so this one is invisible
    /// to it by construction rather than by an exemption.
    pub capabilities: Capabilities,
    /// What a file-level liveness verdict means here. See [`LivenessUnit`].
    ///
    /// Invisible to the frozen-registry parity test for the same reason
    /// `capabilities` is: Python declared no such thing.
    pub liveness_unit: LivenessUnit,
}

pub static LANGUAGE_SPECS: &[LanguageSpec] = &[
    LanguageSpec {
        name: "TypeScript",
        grammar: "typescript",
        extensions: &[".ts", ".mts", ".cts"],
        embedded: &[],
        extractor_id: ExtractorId::TypeScript,
        lsp_id: "typescript",
        viz_color: "#3178c6",
        capabilities: Capabilities::new(CALLS | IMPORTS | REFERENCES | HERITAGE),
        liveness_unit: LivenessUnit::Module,
    },
    LanguageSpec {
        name: "TSX",
        grammar: "tsx",
        extensions: &[".tsx"],
        embedded: &[],
        extractor_id: ExtractorId::Tsx,
        lsp_id: "typescript",
        viz_color: "#3178c6",
        capabilities: Capabilities::new(CALLS | IMPORTS | REFERENCES | HERITAGE),
        liveness_unit: LivenessUnit::Module,
    },
    LanguageSpec {
        name: "JavaScript",
        grammar: "javascript",
        extensions: &[".js", ".jsx", ".mjs", ".cjs"],
        embedded: &[],
        extractor_id: ExtractorId::JavaScript,
        lsp_id: "javascript",
        viz_color: "#f7df1e",
        capabilities: Capabilities::new(CALLS | IMPORTS | REFERENCES | HERITAGE),
        liveness_unit: LivenessUnit::Module,
    },
    LanguageSpec {
        name: "ArkTS",
        grammar: "typescript",
        extensions: &[".ets"],
        embedded: &[],
        extractor_id: ExtractorId::ArkTs,
        lsp_id: "typescript",
        viz_color: "#002b36",
        capabilities: Capabilities::new(CALLS | IMPORTS | REFERENCES | HERITAGE),
        liveness_unit: LivenessUnit::Module,
    },
    LanguageSpec {
        name: "Python",
        grammar: "python",
        extensions: &[".py", ".pyi"],
        embedded: &[],
        extractor_id: ExtractorId::Python,
        lsp_id: "python",
        viz_color: "#3572A5",
        capabilities: Capabilities::new(CALLS | IMPORTS | REFERENCES | HERITAGE),
        liveness_unit: LivenessUnit::Module,
    },
    LanguageSpec {
        name: "Go",
        grammar: "go",
        extensions: &[".go"],
        embedded: &[],
        extractor_id: ExtractorId::Go,
        lsp_id: "gopls",
        viz_color: "#00ADD8",
        capabilities: Capabilities::new(CALLS | IMPORTS | REFERENCES | HERITAGE),
        liveness_unit: LivenessUnit::Module,
    },
    LanguageSpec {
        name: "Rust",
        grammar: "rust",
        extensions: &[".rs"],
        embedded: &[],
        extractor_id: ExtractorId::Rust,
        lsp_id: "rust-analyzer",
        viz_color: "#dea584",
        capabilities: Capabilities::new(CALLS | IMPORTS | REFERENCES | HERITAGE),
        liveness_unit: LivenessUnit::Module,
    },
    LanguageSpec {
        name: "Java",
        grammar: "java",
        extensions: &[".java"],
        embedded: &[],
        extractor_id: ExtractorId::Java,
        lsp_id: "jdtls",
        viz_color: "#b07219",
        capabilities: Capabilities::new(CALLS | IMPORTS | REFERENCES | HERITAGE),
        liveness_unit: LivenessUnit::Module,
    },
    LanguageSpec {
        name: "C#",
        grammar: "csharp",
        extensions: &[".cs"],
        embedded: &[],
        extractor_id: ExtractorId::CSharp,
        lsp_id: "omnisharp",
        viz_color: "#178600",
        capabilities: Capabilities::new(CALLS | IMPORTS | REFERENCES | HERITAGE),
        liveness_unit: LivenessUnit::Module,
    },
    LanguageSpec {
        name: "VB.NET",
        grammar: "vb",
        extensions: &[".vb"],
        embedded: &[],
        extractor_id: ExtractorId::VbNet,
        lsp_id: "vbnet",
        viz_color: "#945db7",
        capabilities: Capabilities::NONE,
        liveness_unit: LivenessUnit::Module,
    },
    LanguageSpec {
        name: "PHP",
        grammar: "php",
        extensions: &[".php", ".phtml"],
        embedded: &[],
        extractor_id: ExtractorId::Php,
        lsp_id: "intelephense",
        viz_color: "#4F5D95",
        capabilities: Capabilities::new(CALLS | IMPORTS | REFERENCES | HERITAGE),
        liveness_unit: LivenessUnit::Module,
    },
    LanguageSpec {
        name: "Ruby",
        grammar: "ruby",
        extensions: &[".rb", ".rake"],
        embedded: &[],
        extractor_id: ExtractorId::Ruby,
        lsp_id: "solargraph",
        viz_color: "#701516",
        capabilities: Capabilities::new(CALLS | IMPORTS | REFERENCES | HERITAGE),
        liveness_unit: LivenessUnit::Module,
    },
    LanguageSpec {
        name: "C",
        grammar: "c",
        extensions: &[".c", ".h"],
        embedded: &[],
        extractor_id: ExtractorId::C,
        lsp_id: "clangd",
        viz_color: "#555555",
        capabilities: Capabilities::new(CALLS | IMPORTS | REFERENCES),
        liveness_unit: LivenessUnit::Module,
    },
    LanguageSpec {
        name: "C++",
        grammar: "cpp",
        extensions: &[".cc", ".cpp", ".cxx", ".C", ".hh", ".hpp", ".hxx"],
        embedded: &[],
        extractor_id: ExtractorId::Cpp,
        lsp_id: "clangd",
        viz_color: "#f34b7d",
        capabilities: Capabilities::new(CALLS | IMPORTS | REFERENCES | HERITAGE),
        liveness_unit: LivenessUnit::Module,
    },
    LanguageSpec {
        name: "Objective-C",
        grammar: "objc",
        extensions: &[".m", ".mm"],
        embedded: &[],
        extractor_id: ExtractorId::ObjC,
        lsp_id: "clangd",
        viz_color: "#438eff",
        capabilities: Capabilities::new(CALLS | IMPORTS | REFERENCES | HERITAGE),
        liveness_unit: LivenessUnit::Module,
    },
    LanguageSpec {
        name: "Metal",
        grammar: "cpp",
        extensions: &[".metal"],
        embedded: &[],
        extractor_id: ExtractorId::Metal,
        lsp_id: "clangd",
        viz_color: "#8f14e9",
        capabilities: Capabilities::new(CALLS | IMPORTS | REFERENCES | HERITAGE),
        liveness_unit: LivenessUnit::Module,
    },
    LanguageSpec {
        name: "CUDA",
        grammar: "cuda",
        extensions: &[".cu", ".cuh"],
        embedded: &[],
        extractor_id: ExtractorId::Cuda,
        lsp_id: "clangd",
        viz_color: "#3A4E3A",
        capabilities: Capabilities::new(CALLS | IMPORTS | REFERENCES | HERITAGE),
        liveness_unit: LivenessUnit::Module,
    },
    LanguageSpec {
        name: "Swift",
        grammar: "swift",
        extensions: &[".swift"],
        embedded: &[],
        extractor_id: ExtractorId::Swift,
        lsp_id: "sourcekit-lsp",
        viz_color: "#F05138",
        capabilities: Capabilities::new(CALLS | IMPORTS | REFERENCES | HERITAGE),
        liveness_unit: LivenessUnit::Module,
    },
    LanguageSpec {
        name: "Kotlin",
        grammar: "kotlin",
        extensions: &[".kt", ".kts"],
        embedded: &[],
        extractor_id: ExtractorId::Kotlin,
        lsp_id: "kotlin-language-server",
        viz_color: "#A97BFF",
        capabilities: Capabilities::new(CALLS | IMPORTS | REFERENCES | HERITAGE),
        liveness_unit: LivenessUnit::Module,
    },
    LanguageSpec {
        name: "Scala",
        grammar: "scala",
        extensions: &[".scala", ".sc"],
        embedded: &[],
        extractor_id: ExtractorId::Scala,
        lsp_id: "metals",
        viz_color: "#c22d40",
        capabilities: Capabilities::new(CALLS | IMPORTS | REFERENCES | HERITAGE),
        liveness_unit: LivenessUnit::Module,
    },
    LanguageSpec {
        name: "Dart",
        grammar: "dart",
        extensions: &[".dart"],
        embedded: &[],
        extractor_id: ExtractorId::Dart,
        lsp_id: "dart-analysis-server",
        viz_color: "#00B4AB",
        capabilities: Capabilities::new(CALLS | IMPORTS | REFERENCES | HERITAGE),
        liveness_unit: LivenessUnit::Module,
    },
    LanguageSpec {
        name: "Svelte",
        grammar: "svelte",
        extensions: &[".svelte"],
        embedded: &["typescript", "javascript", "css", "html"],
        extractor_id: ExtractorId::Svelte,
        lsp_id: "svelte-language-server",
        viz_color: "#ff3e00",
        capabilities: Capabilities::new(CALLS | IMPORTS | REFERENCES | HERITAGE),
        liveness_unit: LivenessUnit::Module,
    },
    LanguageSpec {
        name: "Vue",
        grammar: "vue",
        extensions: &[".vue"],
        // `tsx` is Vue's alone among the four template languages here. Vue
        // single-file components are routinely written with JSX render
        // functions and its own compiler accepts `<script lang="tsx">`.
        // Svelte's template is not JSX, and an Astro `<script>` is plain
        // JS/TS — Astro components that use JSX are `.jsx`/`.tsx` files the
        // registry already claims by extension. Permitting `tsx` there would
        // parse a region under a grammar its framework never compiles it with.
        // `jsx` needs no entry: tree-sitter-javascript parses JSX already.
        embedded: &["typescript", "tsx", "javascript", "css", "html"],
        extractor_id: ExtractorId::Vue,
        lsp_id: "volar",
        viz_color: "#41b883",
        capabilities: Capabilities::new(CALLS | IMPORTS | REFERENCES | HERITAGE),
        liveness_unit: LivenessUnit::Module,
    },
    LanguageSpec {
        name: "Astro",
        grammar: "astro",
        extensions: &[".astro"],
        embedded: &["typescript", "javascript", "css", "html"],
        extractor_id: ExtractorId::Astro,
        lsp_id: "astro-ls",
        viz_color: "#ff5a03",
        capabilities: Capabilities::new(CALLS | IMPORTS | REFERENCES | HERITAGE),
        liveness_unit: LivenessUnit::Module,
    },
    LanguageSpec {
        name: "Liquid",
        grammar: "liquid",
        extensions: &[".liquid"],
        embedded: &["html", "javascript", "css"],
        extractor_id: ExtractorId::Liquid,
        lsp_id: "theme-check",
        viz_color: "#67b8de",
        capabilities: Capabilities::new(CALLS | IMPORTS | REFERENCES),
        liveness_unit: LivenessUnit::Module,
    },
    LanguageSpec {
        name: "Pascal/Delphi",
        grammar: "pascal",
        extensions: &[".pas", ".pp", ".dpr"],
        embedded: &[],
        extractor_id: ExtractorId::Pascal,
        lsp_id: "pascal-lsp",
        viz_color: "#E3F171",
        capabilities: Capabilities::new(CALLS | IMPORTS | REFERENCES),
        liveness_unit: LivenessUnit::Module,
    },
    LanguageSpec {
        name: "Lua",
        grammar: "lua",
        extensions: &[".lua"],
        embedded: &[],
        extractor_id: ExtractorId::Lua,
        lsp_id: "lua-language-server",
        viz_color: "#000080",
        capabilities: Capabilities::new(CALLS | IMPORTS | REFERENCES),
        liveness_unit: LivenessUnit::Module,
    },
    LanguageSpec {
        name: "Luau",
        grammar: "luau",
        extensions: &[".luau"],
        embedded: &[],
        extractor_id: ExtractorId::Luau,
        lsp_id: "luau-lsp",
        viz_color: "#00A2FF",
        capabilities: Capabilities::new(CALLS | IMPORTS | REFERENCES),
        liveness_unit: LivenessUnit::Module,
    },
    LanguageSpec {
        name: "R",
        grammar: "r",
        extensions: &[".r", ".R"],
        embedded: &[],
        extractor_id: ExtractorId::R,
        lsp_id: "r-languageserver",
        viz_color: "#198CE7",
        capabilities: Capabilities::new(CALLS | IMPORTS | REFERENCES),
        liveness_unit: LivenessUnit::Module,
    },
    LanguageSpec {
        name: "CFML",
        grammar: "cfml",
        extensions: &[".cfm", ".cfc"],
        embedded: &[],
        extractor_id: ExtractorId::Cfml,
        lsp_id: "cfls",
        viz_color: "#224f80",
        capabilities: Capabilities::new(IMPORTS),
        liveness_unit: LivenessUnit::Module,
    },
    LanguageSpec {
        name: "COBOL",
        grammar: "cobol",
        extensions: &[".cob", ".cbl", ".cpy"],
        embedded: &[],
        extractor_id: ExtractorId::Cobol,
        lsp_id: "cobol-ls",
        viz_color: "#005ca5",
        capabilities: Capabilities::NONE,
        liveness_unit: LivenessUnit::Module,
    },
    LanguageSpec {
        name: "Erlang",
        grammar: "erlang",
        extensions: &[".erl", ".hrl"],
        embedded: &[],
        extractor_id: ExtractorId::Erlang,
        lsp_id: "erlang-ls",
        viz_color: "#B83998",
        capabilities: Capabilities::new(CALLS | IMPORTS | REFERENCES),
        liveness_unit: LivenessUnit::Module,
    },
    LanguageSpec {
        name: "Solidity",
        grammar: "solidity",
        extensions: &[".sol"],
        embedded: &[],
        extractor_id: ExtractorId::Solidity,
        lsp_id: "solc",
        viz_color: "#AA6746",
        capabilities: Capabilities::new(CALLS | IMPORTS | REFERENCES | HERITAGE),
        liveness_unit: LivenessUnit::Module,
    },
    LanguageSpec {
        name: "Terraform/OpenTofu",
        grammar: "hcl",
        extensions: &[".tf", ".tfvars", ".hcl"],
        embedded: &[],
        extractor_id: ExtractorId::Terraform,
        lsp_id: "terraform-ls",
        viz_color: "#5C4EE5",
        capabilities: Capabilities::new(CALLS | IMPORTS | REFERENCES),
        // A Terraform *directory* is the module. `terraform apply` reads every
        // `.tf` in one folder as one body, and there is no statement an author
        // could write that names a single file in it — so "nothing imports
        // `main.tf`" is true of every well-formed Terraform repository and is
        // never a finding.
        liveness_unit: LivenessUnit::Directory,
    },
    LanguageSpec {
        name: "Nix",
        grammar: "nix",
        extensions: &[".nix"],
        embedded: &[],
        extractor_id: ExtractorId::Nix,
        lsp_id: "nil",
        viz_color: "#7e71de",
        capabilities: Capabilities::new(CALLS | IMPORTS | REFERENCES),
        liveness_unit: LivenessUnit::Module,
    },
];

pub fn find_spec_by_extension(ext: &str) -> Option<&'static LanguageSpec> {
    // The tree walk asks this of every file, most often about an extension no
    // spec claims, which a scan of the registry answers last. The earlier spec
    // wins in both maps, as it did in the scan.
    type ByExtension = std::collections::HashMap<String, &'static LanguageSpec>;
    static INDEX: std::sync::OnceLock<(ByExtension, ByExtension)> = std::sync::OnceLock::new();
    let (exact, folded) = INDEX.get_or_init(|| {
        let (mut exact, mut folded) = (ByExtension::new(), ByExtension::new());
        for spec in LANGUAGE_SPECS.iter() {
            for extension in spec.extensions.iter() {
                exact.entry(extension.to_string()).or_insert(spec);
                folded.entry(extension.to_lowercase()).or_insert(spec);
            }
        }
        (exact, folded)
    });
    let dotted = if ext.starts_with('.') {
        ext.to_string()
    } else {
        format!(".{ext}")
    };
    exact
        .get(&dotted)
        .or_else(|| folded.get(&dotted.to_lowercase()))
        .copied()
}

/// Extractor identity for a path, or `None` when no spec claims the extension.
///
/// `detect_language` answers "which grammar parses this", which is deliberately
/// many-to-one: Metal and C++ both answer `"cpp"`, ArkTS and TypeScript both
/// answer `"typescript"`. That is the right key for the parser and the grammar
/// version, and the wrong one for any rule that is true of the *language* and
/// false of the grammar it borrows. Metal is the live case — `kernel`,
/// `device` and `constant` are declaration qualifiers there and syntax errors
/// in C++ — so the distinction is read from the frozen registry rather than
/// re-derived from a second extension list that could drift out of step with it.
pub fn detect_extractor_id(path: &Path) -> Option<ExtractorId> {
    let ext = path.extension().and_then(|s| s.to_str())?;
    find_spec_by_extension(ext).map(|spec| spec.extractor_id)
}

/// The language a file is *reported* under: its own name when its grammar key
/// is shared with another language, else the grammar key it was extracted with.
///
/// `Extraction::language` is the grammar key, and must stay so — every
/// dispatch site, the cache identity and the capability table are keyed on it.
/// A per-language report keyed the same way files Metal under `cpp` and ArkTS
/// under `typescript`, so a reader asking how Metal resolves is told nothing
/// and the C++ figure silently absorbs it.
///
/// Only a **shared** key is split. A grammar one language owns alone — `hcl`
/// for Terraform — already names exactly one language, and renaming its row
/// would only move a published key. And only a file whose registry entry names
/// `grammar` is relabelled, so a notebook, a config file or a fallback
/// language keeps the key it was stored with.
pub fn report_language<'a>(path: &str, grammar: &'a str) -> &'a str {
    let Some(spec) = Path::new(path)
        .extension()
        .and_then(|ext| ext.to_str())
        .and_then(find_spec_by_extension)
    else {
        return grammar;
    };
    let shared = LANGUAGE_SPECS
        .iter()
        .filter(|other| other.grammar == grammar)
        .nth(1)
        .is_some();
    if spec.grammar == grammar && shared {
        spec.extractor_id.name()
    } else {
        grammar
    }
}

/// Language id for a path, or `"generic"` when unknown.
pub fn detect_language(path: &Path) -> &'static str {
    let filename = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
    if filename == "pyproject.toml"
        || filename == "Cargo.toml"
        || filename == "package.json"
        || filename == "go.mod"
        || filename == "jsconfig.json"
        || filename == "tsconfig.json"
        // Read for the components it registers, which the framework
        // instantiates by name (`androidmanifest::parse_components`).
        || filename == "AndroidManifest.xml"
        // Read for its product types (`wiring::xcode_builds_only_apps`).
        || filename == "project.pbxproj"
        // Read for executable-only C/C++ and C# application proofs (`wiring::module_private_scope_reason`).
        || filename == "CMakeLists.txt"
        || (filename.ends_with(".csproj") && filename.len() > ".csproj".len())
    {
        return "config";
    }
    if matches!(filename, "Makefile" | "makefile" | "GNUmakefile")
        || filename.starts_with("Makefile.")
        || filename.starts_with("GNUmakefile.")
    {
        return "makefile";
    }

    if path.to_str().is_some_and(is_github_workflow_path) {
        return "yaml";
    }

    let ext = path.extension().and_then(|s| s.to_str()).unwrap_or("");
    if let Some(spec) = find_spec_by_extension(ext) {
        spec.grammar
    } else {
        match ext {
            "sh" | "bash" | "zsh" => "shell",
            // Named here rather than left as "generic" so `is_indexable_source`
            // admits them at all. Both are source with real declarations and no
            // linked grammar, so discovery was dropping them before extraction
            // ever ran: 19 `.proto` and 17 `.ps1` files on one corpus that the
            // graph could not see. Tier-2 recovery (`crate::fallback`) reads
            // protobuf `message`/`service`/`rpc` and PowerShell `function`.
            "proto" => "protobuf",
            "ps1" | "psm1" | "psd1" => "powershell",
            "lean" => "lean",
            // A notebook is source, and `crate::notebook` knows how to read it
            // (G5). Named here for the same reason as the two above: discovery
            // admits only what `detect_language` names, so an unnamed extension
            // never reaches an extractor that could handle it.
            "ipynb" => "notebook",
            "html" | "htm" => "html",
            "css" | "scss" | "less" => "css",
            "sql" => "sql",
            "mk" | "mak" => "makefile",
            "yaml" | "yml" => "yaml",
            "json" => "json",
            "toml" => "toml",
            "md" | "markdown" => "markdown",
            _ => "generic",
        }
    }
}

/// Grammars reachable through `detect_language`'s fallback table rather than
/// through `LANGUAGE_SPECS`.
///
/// `find_spec_by_extension` misses these entirely — `.sh` and `.sql` are named
/// only in the `match ext` arm below `detect_language`'s registry lookup — yet
/// both reach a real grammar and both extract calls (`langcalls::shell`,
/// `langcalls::sql`). A capability lookup that consulted only the registry
/// would report them blind and charge working extraction as a coverage hole,
/// which is the same class of error as the list this replaces.
///
/// The prose and data formats are listed at `NONE` deliberately rather than
/// left to the fallback: an explicit row is a decision, an absence is an
/// oversight, and `every_reachable_grammar_declares_capabilities` cannot tell
/// them apart otherwise.
/// Capability rows for the grammars `detect_language` reaches through its
/// fallback table rather than through [`LANGUAGE_SPECS`].
///
/// Public so `language_capabilities.rs` can require a probe for each, the way it
/// already does for the registry. It could not before, and the notebook row was
/// wrong for as long as nothing looked at it.
/// One row carries both facts on purpose. A second table keyed on the same
/// grammar names is a second place to forget a row, and the two would then
/// disagree about a language rather than about a field —
/// `every_reachable_grammar_declares_capabilities` can only catch the one it
/// iterates.
pub const NON_REGISTRY_CAPABILITIES: &[(&str, Capabilities, LivenessUnit)] = &[
    (
        "shell",
        Capabilities::new(CALLS | IMPORTS | REFERENCES),
        LivenessUnit::Module,
    ),
    // A `.sql` file is code: a grammar reads it, it declares views and
    // procedures, and a migration runner or an application names it. It has no
    // *import* extractor, which is a capability gap and is charged as one —
    // deliberately not folded in here, because "we cannot see imports in SQL"
    // and "SQL cannot be stranded" are different claims with different
    // remedies, and `only_source_files_are_charged_as_import_blind` pins the
    // first.
    (
        "sql",
        Capabilities::new(CALLS | REFERENCES),
        LivenessUnit::Module,
    ),
    // Linked tree-sitter grammars (`tree-sitter-proto`, `tree-sitter-powershell`)
    // reached through `detect_language`'s fallback table rather than `LANGUAGE_SPECS`.
    (
        "protobuf",
        Capabilities::new(CALLS | IMPORTS | REFERENCES),
        LivenessUnit::Module,
    ),
    (
        "powershell",
        Capabilities::new(CALLS | IMPORTS | REFERENCES),
        LivenessUnit::Module,
    ),
    // Dedicated reader (`crate::lean`), no linked tree-sitter grammar. Recovers
    // declarations, `extends` supertypes (`HERITAGE`), and type/identifier/call
    // uses on `Extraction::references` (`REFERENCES`).
    (
        "lean",
        Capabilities::new(REFERENCES | HERITAGE),
        LivenessUnit::Module,
    ),
    // Prose, data and config. No grammar is wanted and none will come; these
    // report `ExtractionEngine::NotApplicable` and are excluded from coverage
    // by `Extraction::is_parse_failure`.
    //
    // `LivenessUnit::Data` is what keeps them out of `unwired_candidates`, and
    // it is a claim about the *format* rather than about which engine ran. The
    // exclusion used to ride on `grammar_read_this_file()`, so linking a YAML
    // or JSON grammar would have re-created the historical bug in which every
    // `.md`, `.json` and `.yaml` in every repository was a delete-this
    // suggestion.
    ("markdown", Capabilities::NONE, LivenessUnit::Data),
    ("json", Capabilities::NONE, LivenessUnit::Data),
    ("yaml", Capabilities::NONE, LivenessUnit::Data),
    ("makefile", Capabilities::NONE, LivenessUnit::Data),
    ("toml", Capabilities::NONE, LivenessUnit::Data),
    // Not prose, and no longer `NONE`. `crate::markup` reads a page's markup and
    // a stylesheet's rules, and it reads *uses* as well as declarations — a
    // `class` attribute, an IDREF, a `var(--x)` — so `REFERENCES` is a capability
    // these two now genuinely have. It is declared here, and
    // `testdata/capabilities/probe.{html,css}` were extended to exercise it,
    // because a bit set for a language whose vector stays empty is the same
    // rotting comment `CALL_EXTRACTION_LANGUAGES` was.
    //
    // `LivenessUnit::Data` deliberately does **not** change with it. That unit is
    // what keeps a file out of `unwired_candidates`, and it is a claim about the
    // format, not about which engine ran: a stylesheet nothing imports is linked
    // by a bundler config, a `<link>` tag, or a framework convention this index
    // does not read, so "delete this" is exactly the wrong suggestion. Moving it
    // to `Module` would re-create the historical bug in which every `.md`,
    // `.json` and `.yaml` in every repository was a delete-this candidate, for
    // the file type most likely to be referenced from outside the graph.
    (
        "html",
        Capabilities::new(CALLS | IMPORTS | REFERENCES),
        LivenessUnit::Data,
    ),
    ("css", Capabilities::new(REFERENCES), LivenessUnit::Data),
    ("config", Capabilities::NONE, LivenessUnit::Data),
    ("generic", Capabilities::NONE, LivenessUnit::Data),
    // A notebook is re-parsed with its kernel's grammar, so its capabilities
    // are that grammar's, resolved per file rather than declared here.
    //
    // "Resolved per file" was an intention with no implementation for as long as
    // this row existed. `capabilities_for_language` takes a `&str` and
    // `Extraction::language` for an `.ipynb` stays `"notebook"` — the kernel
    // name goes into `ExtractionEngine::Notebook { kernel_language }` and never
    // into `language` — so every clean notebook took this `NONE` verbatim: it
    // was charged both `CallBlind` and `ImportBlind` with the false reason
    // "`notebook` has no call extractor in this build", dropped from
    // `files_with_call_extraction`, made `file_is_call_blind` for every symbol
    // it declares, and counted into `unwired_candidates`' import-blind
    // exclusions — while `notebook.rs` was filling `extraction.imports` and
    // `extraction.calls` and `grammar_read_this_file()` returned true.
    //
    // [`crate::model::Extraction::capabilities`] is the resolver this comment
    // always described, and every production charge site asks it. This row is
    // the fail-closed answer for a caller holding only the string.
    ("notebook", Capabilities::NONE, LivenessUnit::Module),
];

/// What the extractor can observe in `language`, where `language` is the
/// **grammar** string `detect_language` returns and `Extraction::language`
/// stores.
///
/// The canonical owner. Every consumer asking "did we even look for calls in
/// this file" asks here, so a blind spot and a genuine negative cannot become
/// indistinguishable in one caller while staying distinct in another.
///
/// An unrecognised language is [`Capabilities::NONE`] — fail closed, so a new
/// grammar wired up without a capability row reports as blind rather than
/// silently inheriting a confident verdict it has not earned.
pub fn capabilities_for_language(language: &str) -> Capabilities {
    if let Some(spec) = LANGUAGE_SPECS.iter().find(|s| s.grammar == language) {
        return spec.capabilities;
    }
    NON_REGISTRY_CAPABILITIES
        .iter()
        .find(|(name, _, _)| *name == language)
        .map(|(_, caps, _)| *caps)
        .unwrap_or(Capabilities::NONE)
}

/// What a file-level liveness verdict means for `language`, where `language`
/// is the **grammar** string `detect_language` returns.
///
/// The canonical owner, for the same reason [`capabilities_for_language`] is
/// one: `unwired_candidates`, `files_wholly_inside_clusters` and
/// `analyze_liveness` each used to decide separately which files could be
/// called dead, and three copies of a rule are three chances to disagree about
/// a README.
///
/// An unrecognised language is [`LivenessUnit::Module`], which is fail-*open*
/// for this rule and deliberately so: the cost of a wrong `Module` is one more
/// finding a reader can dismiss, and the cost of a wrong `Data` is a finding
/// that is never shown. `wiring::config_entry_point_symbols` takes the same
/// direction for the same reason.
pub fn liveness_unit_for_language(language: &str) -> LivenessUnit {
    if let Some(spec) = LANGUAGE_SPECS.iter().find(|s| s.grammar == language) {
        return spec.liveness_unit;
    }
    NON_REGISTRY_CAPABILITIES
        .iter()
        .find(|(name, _, _)| *name == language)
        .map(|(_, _, unit)| *unit)
        .unwrap_or(LivenessUnit::Module)
}

/// Why this path is data whatever grammar reads it, or `None`.
///
/// The language table answers for a *format*; this answers for the handful of
/// paths whose format lies about them. `infra/.terraform.lock.hcl` parses as
/// HCL and declares `provider` blocks, so every gate that asks the engine says
/// "a grammar read this" and reports a lockfile as a stranded module. The same
/// shape covers `package-lock.json` — excluded today only because no JSON
/// grammar is linked — and every `.env`, which is credentials rather than
/// code.
///
/// Matched on the **basename**, lowercased, so `Config/.ENV.Production` is the
/// same file as `config/.env.production`. Directory position is not consulted:
/// a lockfile is a lockfile wherever it is checked in.
///
/// Deliberately narrow. Each arm names a file kind whose whole purpose is to
/// be machine-written or machine-read, because the verdict it produces —
/// `FileLiveness::NotCode` — takes the path out of every liveness answer at
/// once. A suffix that is merely *suggestive* of data would hide real findings.
pub fn non_code_path_reason(path: &str) -> Option<&'static str> {
    let normalized = path.replace('\\', "/");
    let name = normalized
        .rsplit('/')
        .next()
        .unwrap_or(&normalized)
        .to_ascii_lowercase();
    if name.is_empty() {
        return None;
    }
    // `.env`, `.env.production`, `.envrc` — and `prod.env` / `x.env`, which is
    // the same file under the other naming convention. A file merely *named*
    // `env` is not one: without the dot there is no delimiter, and
    // `environment.ts` must stay code.
    if name.starts_with(".env") || name.ends_with(".env") {
        return Some("an environment file: values a process reads, never code");
    }
    // `Cargo.lock`, `flake.lock`, `poetry.lock`, `.terraform.lock.hcl`,
    // `package-lock.json`. The `-lock.<ext>` spelling is npm's and pnpm's; the
    // `.lock.<ext>` one is Terraform's.
    if name.ends_with(".lock")
        || name.contains(".lock.")
        || name.contains("-lock.")
        || name == "gemfile.lock"
    {
        return Some("a lockfile: resolved dependency versions written by a tool");
    }
    // Terraform variable *values*. The `.tf` files in the directory read them;
    // nothing imports one, and unlike a `.tf` file it declares no resources at
    // all, so it is data rather than a directory unit.
    if name.ends_with(".tfvars") || name.ends_with(".tfvars.json") {
        return Some("Terraform variable values: data the directory's modules read");
    }
    None
}

/// Whether `language` is one this build has a capability row for at all.
///
/// Distinct from `capabilities_for_language(..).is_none()`, which cannot tell
/// "declared to observe nothing" from "never heard of it". Only the matrix
/// test needs the difference, and it needs it precisely so an unrowed grammar
/// fails loudly instead of defaulting quietly.
pub fn language_capability_is_declared(language: &str) -> bool {
    LANGUAGE_SPECS.iter().any(|s| s.grammar == language)
        || NON_REGISTRY_CAPABILITIES
            .iter()
            .any(|(name, _, _)| *name == language)
}

/// Every language id this build declares, deduplicated and sorted.
///
/// The enumerable form of [`language_capability_is_declared`], and the exact
/// set `detect_language` can return: the registry's grammars plus the fallback
/// table's rows. A consumer that has to hold a row *per language* — the map
/// visualizer's colour table is the first — needs the list itself, not a
/// membership test, or its own coverage check degrades into "the ids I
/// remembered to think of".
pub fn declared_language_ids() -> Vec<&'static str> {
    let mut ids: Vec<&'static str> = LANGUAGE_SPECS
        .iter()
        .map(|spec| spec.grammar)
        .chain(NON_REGISTRY_CAPABILITIES.iter().map(|(name, _, _)| *name))
        .collect();
    ids.sort_unstable();
    ids.dedup();
    ids
}

/// Whether `rel_path` names a single-level GitHub Actions workflow file
/// (`.github/workflows/<name>.yml` or `.yaml`).
pub fn is_github_workflow_path(rel_path: &str) -> bool {
    let norm = rel_path.replace('\\', "/");
    let mut trimmed = norm.as_str();
    while let Some(rest) = trimmed.strip_prefix("./") {
        trimmed = rest;
    }
    let Some(file_name) = trimmed.strip_prefix(".github/workflows/") else {
        return false;
    };
    if file_name.is_empty() || file_name.contains('/') {
        return false;
    }
    let lower = file_name.to_ascii_lowercase();
    let stem = lower
        .strip_suffix(".yaml")
        .or_else(|| lower.strip_suffix(".yml"));
    stem.is_some_and(|s| !s.is_empty())
}

/// Exact VCS and state directory names that are never source code (always
/// excluded, regardless of git tracking).
///
/// Arbitrary root dot-directories (`.github`, `.agents`, `.claude`, …) are
/// deliberately *not* excluded by a wildcard dot rule.
pub const STATE_AND_VCS_DIR_NAMES: &[&str] = &[".git", ".jj", ".hg", ".svn"];

/// Directory names excluded when the tree is not a git repository or the path
/// / directory is untracked.
pub const UNTRACKED_EXCLUDED_DIR_NAMES: &[&str] = &[
    "target",
    "node_modules",
    "dist",
    "build",
    "__pycache__",
    "venv",
    "coverage",
    ".venv",
    ".tox",
    ".idea",
    ".vscode",
    ".cache",
    ".mypy_cache",
    ".pytest_cache",
    ".ruff_cache",
    ".next",
    ".nuxt",
    ".turbo",
    ".parcel-cache",
    ".gradle",
    ".eggs",
    ".sass-cache",
    ".svelte-kit",
    ".astro",
    ".output",
];

/// Outcome of evaluating a repo-relative path against [`PathPolicy`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PathVerdict {
    Indexable,
    NotSource,
    ExcludedByPolicy { rule: String },
}

impl PathVerdict {
    pub fn is_indexable(&self) -> bool {
        matches!(self, Self::Indexable)
    }
}

#[derive(Debug, Clone, Default)]
struct GitTracked {
    files_lower: BTreeSet<String>,
    dirs_lower: BTreeSet<String>,
}

fn has_safe_git_repo(root: &Path) -> bool {
    if std::env::var_os("GIT_DIR").is_some() {
        return true;
    }
    for dir in root.ancestors() {
        let dot_git = dir.join(".git");
        match std::fs::symlink_metadata(&dot_git) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => return false,
            Ok(_) => {}
        }
        let Ok(kind) = std::fs::metadata(&dot_git) else {
            return false;
        };
        let git_dir = if kind.is_dir() {
            dot_git
        } else if kind.is_file() && kind.len() <= 8192 {
            let Ok(bytes) = std::fs::read(&dot_git) else {
                return false;
            };
            let Ok(text) = std::str::from_utf8(&bytes) else {
                return false;
            };
            let Some(target) = text
                .trim()
                .strip_prefix("gitdir:")
                .map(str::trim)
                .filter(|target| !target.is_empty() && !target.contains('\0'))
            else {
                return false;
            };
            dir.join(target)
        } else {
            return false;
        };
        let head = git_dir.join("HEAD");
        return std::fs::metadata(&head).is_ok_and(|meta| meta.is_file());
    }
    false
}

impl GitTracked {
    fn for_root(root: &Path) -> Option<Self> {
        use crate::subprocess::{git, run_bounded, Bounds, GIT_HEAD_DEADLINE};

        if !has_safe_git_repo(root) {
            return None;
        }
        let mut cmd = git(root, ["ls-files", "-z"]).ok()?;
        let captured = run_bounded(
            &mut cmd,
            Bounds {
                deadline: GIT_HEAD_DEADLINE,
                stdout_cap: 32 * 1024 * 1024,
                stderr_cap: 64 * 1024,
            },
        )
        .ok()?;
        if !captured.status.success() || captured.stdout_truncated {
            return None;
        }
        let mut tracked = Self::default();
        for raw in captured.stdout.split(|b| *b == 0) {
            if raw.is_empty() {
                continue;
            }
            let Ok(path) = std::str::from_utf8(raw) else {
                continue;
            };
            let lower = path.replace('\\', "/").to_ascii_lowercase();
            let trimmed = lower.trim_start_matches("./").trim_matches('/');
            if trimmed.is_empty() {
                continue;
            }
            tracked.files_lower.insert(trimmed.to_string());
            let mut prefix = String::new();
            let mut parts = trimmed.split('/').peekable();
            while let Some(part) = parts.next() {
                if parts.peek().is_none() {
                    break;
                }
                if !prefix.is_empty() {
                    prefix.push('/');
                }
                prefix.push_str(part);
                tracked.dirs_lower.insert(prefix.clone());
            }
        }
        Some(tracked)
    }
}

/// Architectural tier classification for a repository file or area path.
///
/// Separates production architecture from supporting non-production directories
/// (benchmarks, probes, vendored trees, hidden configs, fuzzers, and tests)
/// without changing `dc_glob::is_test_path` conformance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AreaClass {
    Production,
    Benchmark,
    Probe,
    Vendored,
    HiddenConfig,
    Fuzz,
    Test,
}

impl AreaClass {
    /// Whether this class belongs in primary production `subsystems`.
    pub const fn is_production(self) -> bool {
        matches!(self, Self::Production)
    }

    /// Stable lowercase category label emitted in `auxiliary_areas[].category`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Production => "production",
            Self::Benchmark => "benchmark",
            Self::Probe => "probe",
            Self::Vendored => "vendored",
            Self::HiddenConfig => "hidden_config",
            Self::Fuzz => "fuzz",
            Self::Test => "test",
        }
    }
}

/// Single owner for path indexability, policy exclusions, and the active
/// rule-set stamp.
///
/// Constructed once per build / scan so `DEVMAP_INDEX_EXCLUDES` and `git
/// ls-files` are read once per build rather than on every path test.
#[derive(Debug, Clone, Default)]
pub struct PathPolicy {
    env_excludes: Vec<String>,
    tracked: Option<GitTracked>,
}

impl PathPolicy {
    /// Build a policy from `DEVMAP_INDEX_EXCLUDES` without a repository root
    /// (treats the tree as untracked).
    pub fn from_env() -> Self {
        Self::with_env_excludes(read_env_exclude_prefixes())
    }

    /// Build a policy for `root`, reading `DEVMAP_INDEX_EXCLUDES` and git
    /// tracked paths once.
    pub fn for_root(root: &Path) -> Self {
        Self {
            env_excludes: read_env_exclude_prefixes(),
            tracked: GitTracked::for_root(root),
        }
    }

    /// Build a policy with explicit `DEVMAP_INDEX_EXCLUDES` prefixes (for tests
    /// that must not mutate process-global environment variables).
    pub fn with_env_excludes(prefixes: Vec<String>) -> Self {
        Self {
            env_excludes: normalize_exclude_prefixes(prefixes),
            tracked: None,
        }
    }

    /// Attach git-tracked state from `root` to an explicit-env policy (for tests).
    pub fn with_root_tracking(mut self, root: &Path) -> Self {
        self.tracked = GitTracked::for_root(root);
        self
    }

    /// Canonical stamp of the active exclusion rule set for persisting on a
    /// generation.
    pub fn rule_set_stamp(&self) -> String {
        serde_json::json!({
            "version": 1,
            "defaults": DEFAULT_INDEX_EXCLUDE_PREFIXES,
            "env_excludes": self.env_excludes,
        })
        .to_string()
    }

    /// Evaluate a repo-relative file path.
    pub fn evaluate(&self, rel_path: &str) -> PathVerdict {
        let Some(norm) = normalize_rel_for_policy(rel_path) else {
            return PathVerdict::NotSource;
        };
        let lower = norm.to_ascii_lowercase();
        let segments: Vec<&str> = lower.split('/').filter(|s| !s.is_empty()).collect();
        if segments.is_empty() {
            return PathVerdict::NotSource;
        }
        if segments.iter().any(|seg| is_state_or_vcs_dir(seg)) {
            return PathVerdict::NotSource;
        }
        if let Some(rule) = self.policy_rule_for_file(&lower, &segments) {
            return PathVerdict::ExcludedByPolicy { rule };
        }
        let lang = detect_language(Path::new(&norm));
        if matches!(lang, "generic") {
            PathVerdict::NotSource
        } else {
            PathVerdict::Indexable
        }
    }

    /// Evaluate a repo-relative directory during discovery.
    ///
    /// Returns `Some(DiscoverySkipReason)` when the entire subtree should be
    /// pruned, or `None` when the walk should descend into it.
    pub fn evaluate_dir(&self, rel_dir: &str) -> Option<crate::model::DiscoverySkipReason> {
        let norm = normalize_rel_for_policy(rel_dir)?;
        let lower = norm.to_ascii_lowercase();
        let segments: Vec<&str> = lower.split('/').filter(|s| !s.is_empty()).collect();
        if segments.is_empty() {
            return None;
        }
        if segments.iter().any(|seg| is_state_or_vcs_dir(seg)) {
            return Some(crate::model::DiscoverySkipReason::NonSource);
        }
        self.policy_rule_for_dir(&lower, &segments)
            .map(|rule| crate::model::DiscoverySkipReason::ExcludedByPolicy { rule })
    }

    /// Whether `rel_path` is excluded by state/VCS rules or index policy.
    pub fn is_excluded(&self, rel_path: &str) -> bool {
        let Some(norm) = normalize_rel_for_policy(rel_path) else {
            return rel_path.replace('\\', "/").is_empty();
        };
        let lower = norm.to_ascii_lowercase();
        let segments: Vec<&str> = lower.split('/').filter(|s| !s.is_empty()).collect();
        if segments.is_empty() {
            return false;
        }
        if segments.iter().any(|seg| is_state_or_vcs_dir(seg)) {
            return true;
        }
        self.policy_rule_for_file(&lower, &segments).is_some()
    }

    /// Whether `rel_path` matches the built-in default or `DEVMAP_INDEX_EXCLUDES`
    /// exclusions (`testdata/`, `vendor/grammars`, or env-configured prefixes).
    pub fn matches_default_or_env_exclude(&self, rel_path: &str) -> bool {
        let Some(norm) = normalize_rel_for_policy(rel_path) else {
            return false;
        };
        let lower = norm.to_ascii_lowercase();
        let segments: Vec<&str> = lower.split('/').filter(|s| !s.is_empty()).collect();
        self.default_or_env_rule(&lower, &segments, false).is_some()
    }

    fn policy_rule_for_file(&self, lower: &str, segments: &[&str]) -> Option<String> {
        let is_file_tracked = self
            .tracked
            .as_ref()
            .is_some_and(|tracked| tracked.files_lower.contains(lower));
        if !is_file_tracked {
            for seg in segments {
                if UNTRACKED_EXCLUDED_DIR_NAMES.contains(seg) {
                    return Some(format!("dir:{seg}"));
                }
            }
        }
        self.default_or_env_rule(lower, segments, false)
    }

    fn policy_rule_for_dir(&self, lower: &str, segments: &[&str]) -> Option<String> {
        let mut prefix = String::new();
        for seg in segments {
            if !prefix.is_empty() {
                prefix.push('/');
            }
            prefix.push_str(seg);
            let dir_tracked = self
                .tracked
                .as_ref()
                .is_some_and(|tracked| tracked.dirs_lower.contains(&prefix));
            if !dir_tracked && UNTRACKED_EXCLUDED_DIR_NAMES.contains(seg) {
                return Some(format!("dir:{seg}"));
            }
        }
        self.default_or_env_rule(lower, segments, true)
    }

    /// Classify a repo-relative file or area path into its architectural tier.
    pub fn classify_area(&self, rel_path: &str) -> AreaClass {
        Self::classify_area_path(rel_path)
    }

    /// Classify a repo-relative file or area path into its architectural tier
    /// without requiring repository tracking context.
    pub fn classify_area_path(rel_path: &str) -> AreaClass {
        let Some(norm) = normalize_rel_for_policy(rel_path) else {
            return AreaClass::Production;
        };
        let lower = norm.to_ascii_lowercase();
        let segments: Vec<&str> = lower.split('/').filter(|s| !s.is_empty()).collect();
        if segments.is_empty() {
            return AreaClass::Production;
        }
        if segments.windows(2).any(|w| w == ["vendor", "grammars"])
            || segments
                .iter()
                .any(|seg| matches!(*seg, "vendor" | "vendored" | "third_party" | "third-party"))
        {
            return AreaClass::Vendored;
        }
        if segments
            .iter()
            .any(|seg| seg.starts_with('.') && *seg != "." && *seg != "..")
        {
            return AreaClass::HiddenConfig;
        }
        if segments
            .iter()
            .any(|seg| matches!(*seg, "fuzz" | "fuzz_targets" | "fuzzers" | "fuzzing"))
        {
            return AreaClass::Fuzz;
        }
        if segments
            .iter()
            .any(|seg| matches!(*seg, "probe" | "probes" | "probe-tasks" | "probe_tasks"))
        {
            return AreaClass::Probe;
        }
        if segments.iter().any(|seg| {
            matches!(
                *seg,
                "bench" | "benches" | "benchmark" | "benchmarks" | "synthetic_benchmarks"
            )
        }) {
            return AreaClass::Benchmark;
        }
        if is_test_path(&norm)
            || segments.iter().any(|seg| {
                matches!(
                    *seg,
                    "test"
                        | "tests"
                        | "spec"
                        | "specs"
                        | "__tests__"
                        | "testing"
                        | "e2e"
                        | "testdata"
                        | "androidtest"
                )
            })
        {
            return AreaClass::Test;
        }
        AreaClass::Production
    }

    fn default_or_env_rule(&self, lower: &str, segments: &[&str], is_dir: bool) -> Option<String> {
        let dir_segments = if is_dir {
            segments
        } else {
            &segments[..segments.len().saturating_sub(1)]
        };
        if dir_segments.contains(&"testdata") {
            return Some("dir:testdata".to_string());
        }
        for prefix in DEFAULT_INDEX_EXCLUDE_PREFIXES {
            if matches_nested_prefix(lower, segments, prefix) {
                return Some(format!("default_prefix:{prefix}"));
            }
        }
        for prefix in &self.env_excludes {
            if lower == *prefix || lower.starts_with(&format!("{prefix}/")) {
                return Some(format!("env_exclude:{prefix}"));
            }
        }
        None
    }
}

fn matches_nested_prefix(lower: &str, segments: &[&str], prefix: &str) -> bool {
    if lower == prefix || lower.starts_with(&format!("{prefix}/")) {
        return true;
    }
    let prefix_segments: Vec<&str> = prefix.split('/').filter(|s| !s.is_empty()).collect();
    !prefix_segments.is_empty()
        && segments
            .windows(prefix_segments.len())
            .any(|window| window == prefix_segments.as_slice())
}

fn is_state_or_vcs_dir(segment_lower: &str) -> bool {
    crate::paths::is_state_dir_name(segment_lower)
        || STATE_AND_VCS_DIR_NAMES.contains(&segment_lower)
}

fn normalize_rel_for_policy(rel_path: &str) -> Option<String> {
    let norm = rel_path.replace('\\', "/");
    if norm.is_empty() {
        return None;
    }
    let trimmed = norm.strip_prefix("./").unwrap_or(&norm);
    if trimmed == "." || trimmed.is_empty() {
        return None;
    }
    Some(trimmed.to_string())
}

fn read_env_exclude_prefixes() -> Vec<String> {
    let Ok(extra) = std::env::var(INDEX_EXCLUDES_ENV) else {
        return Vec::new();
    };
    normalize_exclude_prefixes(extra.split(',').map(str::to_string))
}

fn normalize_exclude_prefixes<I: IntoIterator<Item = String>>(raw: I) -> Vec<String> {
    let mut prefixes: Vec<String> = raw
        .into_iter()
        .map(|item| item.trim().trim_matches('/').to_ascii_lowercase())
        .filter(|item| !item.is_empty())
        .collect();
    prefixes.sort();
    prefixes.dedup();
    prefixes
}

/// Canonical test-path predicate for DevMap.
///
/// Delegates directory and affix matching to `dc_glob::is_test_path` (never a
/// substring match on `test_`) and adds ecosystem rules (`conftest.py`,
/// `androidTest`, and the dotfile guard).
pub fn is_test_path(path: &str) -> bool {
    is_test_path_with_fixtures(path, true)
}

/// Same as [`is_test_path`], optionally excluding `testdata/` directories when
/// fixture exemptions are tracked separately (such as liveness `is_fixture_path`).
pub fn is_test_path_with_fixtures(path: &str, include_testdata: bool) -> bool {
    let norm = path.replace('\\', "/");
    let name = norm.rsplit('/').next().unwrap_or(&norm);
    let bare_name = !name.contains('.')
        && matches!(
            name.to_lowercase().as_str(),
            "test" | "tests" | "spec" | "specs" | "androidtest"
        );
    if (!bare_name && dc_glob::is_test_file_name(name)) || name.eq_ignore_ascii_case("conftest.py")
    {
        return true;
    }
    if name.starts_with('.') {
        return false;
    }
    let directories: Vec<&str> = norm.split('/').collect();
    let directories = &directories[..directories.len().saturating_sub(1)];
    let in_test_dir = if include_testdata {
        dc_glob::in_test_directory(&norm)
    } else {
        let outside_fixtures = directories
            .iter()
            .filter(|segment| !segment.eq_ignore_ascii_case("testdata"))
            .fold(String::new(), |acc, segment| acc + segment + "/");
        dc_glob::in_test_directory(&(outside_fixtures + name))
    };
    in_test_dir
        || directories
            .iter()
            .any(|segment| segment.eq_ignore_ascii_case("androidtest"))
}

/// Whether a relative path is inside a VCS, build, environment, or devmap-owned
/// namespace without repository tracking context.
///
/// Prefer [`PathPolicy::for_root`] when a repository root is available so
/// tracked files under directory names such as `src/build/x.rs` stay admitted.
pub fn is_ignored_path(rel_path: &str) -> bool {
    PathPolicy::from_env().is_excluded(rel_path)
}

/// The runes Svelte 5 compiles, without the `$`: `$state`, `$derived`,
/// `$effect`, `$props`, `$bindable`, `$inspect` and `$host` (the rune list of
/// the Svelte documentation; `$state.raw`, `$derived.by`, `$effect.pre`,
/// `$props.id` and the like are members of these).
///
/// The one list. The extractor reads it to tell a rune from a `$store` read,
/// and the resolver's host-global table answers from it, so neither keeps a
/// copy that can drift from the other.
pub const SVELTE_RUNES: &[&str] = &[
    "state", "derived", "effect", "props", "bindable", "inspect", "host",
];

/// Whether `name` (the identifier after the `$`) is a Svelte rune.
pub fn is_svelte_rune(name: &str) -> bool {
    SVELTE_RUNES.contains(&name)
}

/// Environment variable naming extra path prefixes to exclude from discovery.
///
/// Comma-separated repo-relative prefixes (forward slashes). Empty components
/// are ignored. Documented so hosts can widen the default without patching the
/// binary; the defaults themselves are [`DEFAULT_INDEX_EXCLUDE_PREFIXES`] and
/// the `testdata` directory-segment rule.
pub const INDEX_EXCLUDES_ENV: &str = "DEVMAP_INDEX_EXCLUDES";

/// Built-in path prefixes excluded from indexing (in addition to a `testdata`
/// directory segment anywhere in the path).
///
/// `vendor/grammars` holds tree-sitter C sources — including multi-megabyte
/// generated parsers — that are build inputs for this tool, not corpus for it.
pub const DEFAULT_INDEX_EXCLUDE_PREFIXES: &[&str] = &["vendor/grammars"];

/// Whether `rel_path` matches the default (or env-extended) index exclusions.
///
/// A `testdata` *directory* segment is always excluded — fixtures are not
/// coverage. A file *named* `testdata` at the leaves is not, matching the
/// fixture-path rule elsewhere.
pub fn is_default_index_excluded(rel_path: &str) -> bool {
    PathPolicy::from_env().matches_default_or_env_exclude(rel_path)
}

/// The Swift *module* a file belongs to, derived from its path.
///
/// A Swift target is a module: every file under it shares one unqualified
/// namespace, and `import MarkDevKit` names that module, not a file. Same-module
/// files import each other not at all — the Java-package / Go-package shape.
///
/// Derived from the path, not from a build graph this kernel does not read:
///
/// * `Sources/<Name>/…` and `Tests/<Name>/…` (Swift Package Manager) → `Name`
/// * otherwise skip generic containers (`app`, `src`, `lib`, platform folders)
///   and take the next directory (`app/MarkDevKit/Editor/Foo.swift` → `MarkDevKit`)
///
/// The container list is a *path convention*, not a reserved module name.
/// SPM packages routinely call the target `App` or `Lib`; those sit in
/// `Sources/App` and `Sources/Lib`, and treating them as the same `app`/`lib`
/// folders the fallback skips left every file in those modules without a
/// module identity. Same-module lookup then never fired, and a bare `run()`
/// fell through to AmbiguousGlobal against every other `run` in the corpus.
///
/// `Package.swift` is a manifest, not a module member. A `.swift` file with no
/// remaining directory after those rules belongs to no module this function
/// can name, and same-module lookup simply does not fire for it.
pub fn swift_module_of(path: &str) -> Option<String> {
    let path = path.replace('\\', "/");
    if !path.ends_with(".swift") {
        return None;
    }
    let filename = path.rsplit('/').next().unwrap_or(&path);
    if filename == "Package.swift" {
        return None;
    }
    let mut dirs: Vec<&str> = path.split('/').collect();
    dirs.pop();
    for (index, segment) in dirs.iter().enumerate() {
        if matches!(*segment, "Sources" | "Tests") {
            if let Some(name) = dirs.get(index + 1).copied().filter(|name| !name.is_empty()) {
                return Some(name.to_string());
            }
        }
    }
    let remaining: Vec<&str> = dirs
        .into_iter()
        .filter(|segment| !is_swift_generic_container(segment))
        .collect();
    remaining
        .first()
        .copied()
        .filter(|name| !name.is_empty())
        .map(str::to_string)
}

fn is_swift_generic_container(segment: &str) -> bool {
    matches!(
        segment.to_ascii_lowercase().as_str(),
        "app"
            | "src"
            | "lib"
            | "ios"
            | "macos"
            | "osx"
            | "watchos"
            | "tvos"
            | "ipados"
            | "visionos"
            | "catalyst"
            | "tests"
            | "sources"
    )
}

/// Whether a relative path should be indexed as source (not binary / build noise).
pub fn is_indexable_source(rel_path: &str) -> bool {
    PathPolicy::from_env().evaluate(rel_path).is_indexable()
}

/// The grammar identity a parsing build stamps on each language's payloads,
/// written down so a build without grammars can compare against it.
///
/// A parsing build computes these at runtime (`cache::grammar_version_for`):
/// the grammar package and version from `Cargo.lock`, the parser's ABI from the
/// linked grammar, and the embedded grammars a template language routes to.
/// A query-only build — GitPulse links `devmap-query` with `parse` off — has
/// none of the three, so it could never say whether a store was current: every
/// `status` it answered carried `analyzer_freshness: null` for a store the CLI
/// reported fresh.
///
/// `cache::tests::the_committed_grammar_identities_are_the_compiled_ones`
/// compares every declared language against the runtime answer, so a grammar
/// bump fails that test with the replacement table in its message rather than
/// drifting. A language absent from this table has no linked grammar and is
/// `unavailable:{language}`, the same answer `grammar_version_for` gives it.
pub const PAYLOAD_GRAMMAR_IDENTITIES: &[(&str, &str)] = &[
    ("astro", "tree-sitter-astro-next@0.1.1:astro:abi14+embedded[tree-sitter-typescript@0.23.2:typescript:abi14,tree-sitter-javascript@0.23.1:javascript:abi14]"),
    ("c", "tree-sitter-c@0.24.2:c:abi15+embedded[tree-sitter-cpp@0.23.4:cpp:abi14]"),
    ("cfml", "tree-sitter-cfml@0.26.36:cfml:abi15"),
    ("cpp", "tree-sitter-cpp@0.23.4:cpp:abi14"),
    ("csharp", "tree-sitter-c-sharp@0.23.5:csharp:abi15"),
    ("cuda", "tree-sitter-cuda@0.21.2:cuda:abi15"),
    ("dart", "tree-sitter-dart@0.2.0:dart:abi15"),
    ("erlang", "tree-sitter-erlang@0.20.0:erlang:abi14"),
    ("go", "tree-sitter-go@0.23.4:go:abi14"),
    ("hcl", "tree-sitter-hcl@1.1.0:hcl:abi15"),
    ("html", "unavailable:html+embedded[tree-sitter-javascript@0.23.1:javascript:abi14,tree-sitter-typescript@0.23.2:typescript:abi14,tree-sitter-typescript@0.23.2:tsx:abi14]"),
    ("java", "tree-sitter-java@0.23.5:java:abi14"),
    ("javascript", "tree-sitter-javascript@0.23.1:javascript:abi14"),
    ("kotlin", "tree-sitter-kotlin-ng@1.1.0:kotlin:abi14"),
    ("liquid", "vendored/tree-sitter-liquid@depth1:liquid:abi14+embedded[tree-sitter-javascript@0.23.1:javascript:abi14]"),
    ("lua", "tree-sitter-lua@0.5.0:lua:abi15"),
    ("luau", "tree-sitter-luau@1.2.0:luau:abi14"),
    ("nix", "tree-sitter-nix@0.3.0:nix:abi13"),
    ("notebook", "unavailable:notebook+embedded[tree-sitter-python@0.23.6:python:abi14,tree-sitter-r@1.3.0:r:abi14,unavailable:julia,tree-sitter-typescript@0.23.2:typescript:abi14,tree-sitter-rust@0.24.2:rust:abi15,tree-sitter-scala@0.26.2:scala:abi15]"),
    ("objc", "tree-sitter-objc@3.0.2:objc:abi14+embedded[tree-sitter-cpp@0.23.4:cpp:abi14]"),
    ("pascal", "tree-sitter-pascal@0.10.2:pascal:abi14"),
    ("php", "tree-sitter-php@0.24.2:php:abi15"),
    ("powershell", "tree-sitter-powershell@0.26.6:powershell:abi15"),
    ("protobuf", "tree-sitter-proto@0.6.1:protobuf:abi15"),
    ("python", "tree-sitter-python@0.23.6:python:abi14"),
    ("r", "tree-sitter-r@1.3.0:r:abi14"),
    ("ruby", "tree-sitter-ruby@0.23.1:ruby:abi14"),
    ("rust", "tree-sitter-rust@0.24.2:rust:abi15"),
    ("scala", "tree-sitter-scala@0.26.2:scala:abi15"),
    ("shell", "tree-sitter-bash@0.25.1:shell:abi15"),
    ("solidity", "tree-sitter-solidity@1.2.13:solidity:abi15"),
    ("sql", "tree-sitter-sequel@0.3.11:sql:abi14"),
    ("svelte", "tree-sitter-svelte-ng@1.0.2:svelte:abi14+embedded[tree-sitter-typescript@0.23.2:typescript:abi14,tree-sitter-javascript@0.23.1:javascript:abi14]"),
    ("swift", "tree-sitter-swift@0.7.4:swift:abi15"),
    ("tsx", "tree-sitter-typescript@0.23.2:tsx:abi14"),
    ("typescript", "tree-sitter-typescript@0.23.2:typescript:abi14"),
    ("vue", "vendored/tree-sitter-vue@ce8011a:vue:abi15+embedded[tree-sitter-typescript@0.23.2:typescript:abi14,tree-sitter-typescript@0.23.2:tsx:abi14,tree-sitter-javascript@0.23.1:javascript:abi14]"),
];

/// The grammar identity a parsing build of this version stamps for `language`,
/// answered without linking a grammar. See [`PAYLOAD_GRAMMAR_IDENTITIES`].
pub fn payload_grammar_identity(language: &str) -> String {
    PAYLOAD_GRAMMAR_IDENTITIES
        .iter()
        .find(|(name, _)| *name == language)
        .map(|(_, identity)| (*identity).to_string())
        .unwrap_or_else(|| format!("unavailable:{language}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_language_authority_covers_all_specs_and_extractors() {
        // closes X8
        let required_alternate_extensions = [
            ".pyi", ".mts", ".cts", ".ets", ".phtml", ".mm", ".sc", ".dpr", ".cuh", ".cpy", ".hrl",
        ];
        for ext in &required_alternate_extensions {
            assert!(
                find_spec_by_extension(ext).is_some(),
                "Dropped alternate extension missing from LanguageSpec: {}",
                ext
            );
        }

        // Assert every spec routes to a named extractor
        for spec in LANGUAGE_SPECS {
            assert!(!spec.extractor_id.name().is_empty());
        }
    }

    /// Every extractor's name is pinned, distinct, and reachable from a spec.
    ///
    /// `ExtractorId::name` is the language identity written into the extraction
    /// cache key, the generation store, and every `language` filter in the query
    /// layer. Replacing the whole body with a single constant passed the old
    /// `!is_empty()` check, and that collapse would make every language share
    /// one cache key — one language's payload served for another's file.
    /// Four extractors deliberately differ from the tree-sitter grammar they
    /// reuse (arkts on the typescript grammar, vbnet on vb, metal on cpp,
    /// terraform on hcl), so the mapping is pinned here rather than derived.
    #[test]
    fn every_extractor_name_is_pinned_distinct_and_reachable() {
        let expected: &[(ExtractorId, &str)] = &[
            (ExtractorId::TypeScript, "typescript"),
            (ExtractorId::Tsx, "tsx"),
            (ExtractorId::JavaScript, "javascript"),
            (ExtractorId::ArkTs, "arkts"),
            (ExtractorId::Python, "python"),
            (ExtractorId::Go, "go"),
            (ExtractorId::Rust, "rust"),
            (ExtractorId::Java, "java"),
            (ExtractorId::CSharp, "csharp"),
            (ExtractorId::VbNet, "vbnet"),
            (ExtractorId::Php, "php"),
            (ExtractorId::Ruby, "ruby"),
            (ExtractorId::C, "c"),
            (ExtractorId::Cpp, "cpp"),
            (ExtractorId::ObjC, "objc"),
            (ExtractorId::Metal, "metal"),
            (ExtractorId::Cuda, "cuda"),
            (ExtractorId::Swift, "swift"),
            (ExtractorId::Kotlin, "kotlin"),
            (ExtractorId::Scala, "scala"),
            (ExtractorId::Dart, "dart"),
            (ExtractorId::Svelte, "svelte"),
            (ExtractorId::Vue, "vue"),
            (ExtractorId::Astro, "astro"),
            (ExtractorId::Liquid, "liquid"),
            (ExtractorId::Pascal, "pascal"),
            (ExtractorId::Lua, "lua"),
            (ExtractorId::Luau, "luau"),
            (ExtractorId::R, "r"),
            (ExtractorId::Cfml, "cfml"),
            (ExtractorId::Cobol, "cobol"),
            (ExtractorId::Erlang, "erlang"),
            (ExtractorId::Solidity, "solidity"),
            (ExtractorId::Terraform, "terraform"),
            (ExtractorId::Nix, "nix"),
            (ExtractorId::GenericTreeSitter, "generic"),
        ];

        let mut seen = std::collections::BTreeSet::new();
        for (id, name) in expected {
            assert_eq!(id.name(), *name, "{id:?} must keep its pinned name");
            assert!(seen.insert(*name), "two extractors share the name {name}");
        }

        // A new variant added without a name entry here is caught, because every
        // extractor a spec routes to must be pinned above.
        for spec in LANGUAGE_SPECS {
            assert!(
                expected.iter().any(|(id, _)| *id == spec.extractor_id),
                "{} routes to unpinned extractor {:?}",
                spec.name,
                spec.extractor_id
            );
        }
    }

    /// Every non-grammar file type detects as itself, and every config
    /// filename as `config`.
    ///
    /// Each of these was independently deletable. The fallback arms are what
    /// keep a `.sql` or `.yaml` file from being labelled `generic`, which the
    /// query layer's `--language` filters and the per-language coverage counts
    /// both read. The config filenames are checked before the extension, so
    /// dropping one silently reclassifies `tsconfig.json` as plain `json` and
    /// `Cargo.toml` as plain `toml`.
    /// A shared grammar key is split into the languages that share it; a key
    /// one language owns, and a file no registry entry claims, keep their key.
    #[test]
    fn a_report_splits_only_a_shared_grammar_key() {
        assert_eq!(report_language("kernels/a.metal", "cpp"), "metal");
        assert_eq!(report_language("src/a.cpp", "cpp"), "cpp");
        assert_eq!(report_language("entry/a.ets", "typescript"), "arkts");
        assert_eq!(report_language("src/a.ts", "typescript"), "typescript");
        assert_eq!(report_language("main.tf", "hcl"), "hcl");
        assert_eq!(report_language("a.ipynb", "notebook"), "notebook");
        assert_eq!(report_language("Cargo.toml", "config"), "config");
    }

    #[test]
    fn detect_language_pins_config_names_and_fallback_extensions() {
        for filename in [
            "pyproject.toml",
            "Cargo.toml",
            "package.json",
            "go.mod",
            "jsconfig.json",
            "tsconfig.json",
            "AndroidManifest.xml",
            "project.pbxproj",
        ] {
            assert_eq!(
                detect_language(Path::new(filename)),
                "config",
                "{filename} must detect as config, not by extension"
            );
            // Also when nested, since detection reads the file name not the path.
            assert_eq!(
                detect_language(&Path::new("pkg/sub").join(filename)),
                "config",
                "nested {filename} must detect as config"
            );
        }

        // A file that merely shares the extension is not a config file.
        assert_eq!(detect_language(Path::new("data.toml")), "toml");
        assert_eq!(detect_language(Path::new("data.json")), "json");

        for (ext, expected) in [
            ("sh", "shell"),
            ("bash", "shell"),
            ("zsh", "shell"),
            ("html", "html"),
            ("htm", "html"),
            ("css", "css"),
            ("scss", "css"),
            ("less", "css"),
            ("sql", "sql"),
            ("yaml", "yaml"),
            ("yml", "yaml"),
            ("json", "json"),
            ("toml", "toml"),
            ("md", "markdown"),
            ("markdown", "markdown"),
        ] {
            assert_eq!(
                detect_language(Path::new(&format!("doc.{ext}"))),
                expected,
                ".{ext} must detect as {expected}"
            );
        }

        // An unknown extension, and no extension at all, fall back to generic.
        assert_eq!(detect_language(Path::new("thing.qqq")), "generic");
        assert_eq!(detect_language(Path::new("LICENSE")), "generic");
    }

    /// Dotted directories are pruned, but the walk root itself is not.
    ///
    /// The `.`-prefix branch is the only thing that prunes tooling directories
    /// outside the hard-coded list (`.cache`, `.mypy_cache`, `.next`, …).
    /// Deleting its negation makes the branch unreachable and every such
    /// directory gets walked. Its `first != "."` clause is what keeps the walk
    /// root `.` admissible — without it `is_ignored_path(".")` is true and a
    /// walk rooted at `.` prunes itself, indexing nothing.
    ///
    /// (`&&` -> `||` at the outer guard is an equivalent mutant: the inner
    /// condition can only hold when the outer one does, since `first` is
    /// `norm`'s first path component.)
    #[test]
    fn dotted_directories_are_pruned_but_the_walk_root_is_not() {
        for dotted in [".cache/blob", ".mypy_cache/x/y", ".next/build/out"] {
            assert!(
                is_ignored_path(dotted),
                "{dotted} is a tooling directory and must be pruned"
            );
        }

        assert!(
            !is_ignored_path("."),
            "the walk root must stay admissible, or a walk rooted at `.` indexes nothing"
        );
        assert!(
            !is_ignored_path("./src/main.rs"),
            "a `./`-prefixed source is admissible"
        );
        assert!(
            !is_ignored_path("src/.keep"),
            "a dotfile below the root is not a dotted dir"
        );
    }

    #[test]
    fn detects_python_and_skips_target() {
        assert_eq!(detect_language(Path::new("pkg/mod.py")), "python");
        assert!(!is_indexable_source("target/debug/foo"));
        assert!(!is_indexable_source(".devcouncil/state.sqlite"));
        assert!(is_ignored_path(".devcouncil/codeintel/index.sqlite-wal"));
        assert!(is_ignored_path("pkg/node_modules/dependency.js"));
        assert!(!is_ignored_path("src/main.rs"));
        assert!(is_indexable_source("src/main.rs"));
        assert!(is_indexable_source("Cargo.toml"));
    }

    /// Discovery, not extraction, was dropping these.
    ///
    /// `is_indexable_source` admits a path only when `detect_language` names
    /// it, so an unnamed extension is invisible before any extractor runs —
    /// tier-2 recovery cannot rescue a file the walk never yields. Both of
    /// these are source with real declarations and no linked grammar, and a
    /// scan of one working tree found 19 `.proto` and 17 `.ps1` files that the
    /// graph could not see at all.
    #[test]
    fn grammarless_source_languages_are_still_discovered() {
        for (path, language) in [
            ("api/v1/user.proto", "protobuf"),
            ("scripts/deploy.ps1", "powershell"),
            ("scripts/mod.psm1", "powershell"),
            ("scripts/mod.psd1", "powershell"),
        ] {
            assert_eq!(detect_language(Path::new(path)), language, "{path}");
            assert!(
                is_indexable_source(path),
                "{path} must reach extraction to be recoverable by tier 2"
            );
        }
    }

    #[test]
    fn swift_module_of_follows_spm_then_the_target_directory() {
        assert_eq!(
            swift_module_of("Sources/App/main.swift").as_deref(),
            Some("App")
        );
        assert_eq!(
            swift_module_of("Sources/Lib/Core.swift").as_deref(),
            Some("Lib"),
            "SPM module names are not the app/src/lib path convention"
        );
        assert_eq!(
            swift_module_of("Tests/AppTests/AppTests.swift").as_deref(),
            Some("AppTests")
        );
        assert_eq!(
            swift_module_of("app/MarkDevKit/Editor/Foo.swift").as_deref(),
            Some("MarkDevKit")
        );
        assert_eq!(
            swift_module_of("desktop/Sources/Tauri/Host.swift").as_deref(),
            Some("Tauri")
        );
        assert_eq!(swift_module_of("Package.swift"), None);
        assert_eq!(swift_module_of("Main.swift"), None);
        assert_eq!(swift_module_of("src/lib.rs"), None);
    }

    #[test]
    fn makefile_detection_covers_names_prefixes_and_extensions() {
        for path in [
            "Makefile",
            "makefile",
            "GNUmakefile",
            "Makefile.in",
            "Makefile.local",
            "GNUmakefile.am",
            "sub/Makefile",
            "mk/rules.mk",
            "defs.mak",
        ] {
            assert_eq!(detect_language(Path::new(path)), "makefile", "{path}");
            assert!(is_indexable_source(path), "{path} must be indexable");
        }
        assert_eq!(liveness_unit_for_language("makefile"), LivenessUnit::Data);
    }

    #[test]
    fn workflow_paths_are_single_level_and_only_vcs_state_and_tooling_dot_dirs_are_ignored() {
        for valid in [
            ".github/workflows/ci.yml",
            ".github/workflows/release.YAML",
            "./.github/workflows/build.yaml",
            ".github\\workflows\\test.yml",
        ] {
            assert!(is_github_workflow_path(valid), "{valid} must match");
            assert!(!is_ignored_path(valid), "{valid} must not be ignored");
            assert!(is_indexable_source(valid), "{valid} must be indexable");
        }

        for rejected in [
            ".github/workflows/.yml",
            ".github/workflows/.yaml",
            ".github/workflows/nested/ci.yml",
            ".github/workflows/",
            ".github/dependabot.yml",
            ".github/CODEOWNERS",
            ".git/workflows/ci.yml",
            ".devcouncil/workflows/ci.yml",
            "foo/.github/workflows/ci.yml",
            "workflows/ci.yml",
        ] {
            assert!(
                !is_github_workflow_path(rejected),
                "{rejected} must not match workflow path"
            );
        }

        // PathPolicy (owner ruling 2026-11-29): `.github` is neither VCS nor
        // state nor an untracked tooling directory, so `is_ignored_path` (the
        // policy without tracking context) admits every file under it; the
        // shapes above that are not workflow files are admitted all the same.
        for admitted in [
            ".github/dependabot.yml",
            ".github/CODEOWNERS",
            ".github/workflows/nested/ci.yml",
            ".github/workflows/.yml",
        ] {
            assert!(!is_ignored_path(admitted), "{admitted} must not be ignored");
        }
        // VCS and state directories stay excluded whatever their tracking, and
        // an untracked tooling directory is excluded by policy.
        for ignored in [
            ".git/config",
            ".jj/repo/store",
            ".hg/store/data",
            ".svn/entries",
            ".devcouncil/codeintel/devmap.sqlite",
            ".devmap/codeintel/devmap.sqlite",
            ".cache/blob",
        ] {
            assert!(is_ignored_path(ignored), "{ignored} must stay ignored");
        }
    }

    #[test]
    fn nested_vendor_grammars_paths_are_excluded_by_default_policy() {
        let policy = PathPolicy::with_env_excludes(Vec::new());
        for excluded in [
            "vendor/grammars/cobol/parser.c",
            "rust/vendor/grammars/cobol/parser.c",
            "rust/vendor/grammars/vue/scanner.c",
            "a/b/vendor/grammars/liquid/parser.c",
            "rust\\vendor\\grammars\\cobol\\parser.c",
        ] {
            assert!(
                policy.matches_default_or_env_exclude(excluded),
                "{excluded} must match nested vendor/grammars exclusion"
            );
            assert!(
                matches!(
                    policy.evaluate(excluded),
                    PathVerdict::ExcludedByPolicy { ref rule }
                        if rule == "default_prefix:vendor/grammars"
                ),
                "{excluded} must be excluded by default_prefix:vendor/grammars"
            );
        }
        for excluded_dir in [
            "vendor/grammars",
            "rust/vendor/grammars",
            "rust/vendor/grammars/cobol",
        ] {
            assert!(
                matches!(
                    policy.evaluate_dir(excluded_dir),
                    Some(crate::model::DiscoverySkipReason::ExcludedByPolicy { ref rule })
                        if rule == "default_prefix:vendor/grammars"
                ),
                "{excluded_dir} directory must be pruned"
            );
        }
        for admitted in [
            "rust/devmap-extract/src/languages.rs",
            "rust/vendor_grammars/cobol/parser.c",
            "src/grammars/cobol.rs",
        ] {
            assert!(
                !policy.matches_default_or_env_exclude(admitted),
                "{admitted} must not match vendor/grammars exclusion"
            );
        }
    }

    #[test]
    fn area_class_separates_production_from_supporting_directories() {
        let policy = PathPolicy::with_env_excludes(Vec::new());
        for (path, expected) in [
            ("antigravity/config/default.json", AreaClass::Production),
            ("antigravity/config", AreaClass::Production),
            (
                "backend/contracts/tools/tools.v1.json",
                AreaClass::Production,
            ),
            ("protocols/test-paths/v1.json", AreaClass::Production),
            ("protocols/mcp/v1.json", AreaClass::Production),
            ("rust/devmap-query/src/manifest.rs", AreaClass::Production),
            ("benchmarks/agenttokens/run.py", AreaClass::Benchmark),
            ("benchmarks/agenttokens", AreaClass::Benchmark),
            (
                "rust/dc-sparse-encode/benches/encode.rs",
                AreaClass::Benchmark,
            ),
            ("tests/synthetic_benchmarks/run.py", AreaClass::Benchmark),
            (
                "docs/devmap/design/probes/rust-type-paths/src/lib.rs",
                AreaClass::Probe,
            ),
            (
                "docs/devmap/design/probes/cstyle-import-using",
                AreaClass::Probe,
            ),
            (
                "benchmarks/agenttokens/probe-tasks/task.md",
                AreaClass::Probe,
            ),
            ("rust/vendor/grammars/cobol/parser.c", AreaClass::Vendored),
            ("vendor/grammars/vue", AreaClass::Vendored),
            ("third_party/sqlite/sqlite3.c", AreaClass::Vendored),
            (
                ".github/actions/setup-gusset/action.yml",
                AreaClass::HiddenConfig,
            ),
            (".github/workflows/ci.yml", AreaClass::HiddenConfig),
            (".cargo/config.toml", AreaClass::HiddenConfig),
            (".claude/agents/reviewer.md", AreaClass::HiddenConfig),
            (".codex/agents", AreaClass::HiddenConfig),
            ("rust/fuzz/fuzz_targets/parse.rs", AreaClass::Fuzz),
            ("rust/fuzz", AreaClass::Fuzz),
            ("rust/devmap-query/tests/it.rs", AreaClass::Test),
            ("rust/devmap-query/tests", AreaClass::Test),
            ("tests/unit/test_cli.py", AreaClass::Test),
            ("src/core_test.go", AreaClass::Test),
        ] {
            assert_eq!(
                policy.classify_area(path),
                expected,
                "unexpected AreaClass for {path}"
            );
        }
        assert!(AreaClass::Production.is_production());
        assert!(!AreaClass::Benchmark.is_production());
        assert_eq!(AreaClass::HiddenConfig.as_str(), "hidden_config");
        assert_eq!(AreaClass::Vendored.as_str(), "vendored");
    }
}
