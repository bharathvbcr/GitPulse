//! Multi-language syntax highlighting extending MarkDev's six tree-sitter grammars.
//!
//! Calls `crate::syntax::highlight` first for the languages MarkDev parses with
//! tree-sitter, and falls back to a deterministic pure-Rust lexer covering 100+
//! language identifiers, aliases, and file extensions (TypeScript/TSX, Go,
//! Svelte, HTML, CSS, C/C++, Java, Kotlin, SQL, YAML, TOML, Dockerfile,
//! Markdown, Protobuf, and more).
//!
//! All returned offsets are UTF-16 code units matching JavaScript string
//! indices, and oversized or NUL-bearing inputs are refused with an explicit
//! error so a truncated highlight never looks complete.

use crate::syntax::SyntaxHighlightSpan;

/// Matches `markdev_highlight::MAX_HIGHLIGHT_CODE_BYTES` (1 MiB).
pub const MAX_HIGHLIGHT_BYTES: usize = 1024 * 1024;
/// Hard ceiling on emitted spans to guard against pathological inputs.
pub const MAX_EMITTED_SPANS: usize = 250_000;
const MAX_LANGUAGE_LEN: usize = 64;

/// Lexer family governing comment, string, tag, and keyword rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LangFamily {
    JsLike,
    Rust,
    Go,
    Python,
    CLike,
    Jvm,
    CSharp,
    Swift,
    Ruby,
    Php,
    Shell,
    Sql,
    HtmlXml,
    SvelteVue,
    Css,
    Json,
    Yaml,
    TomlIni,
    Markdown,
    Dockerfile,
    Makefile,
    Protobuf,
    GraphQl,
    Hcl,
    Functional,
    Lua,
    Diff,
    LaTeX,
    Asm,
}

#[derive(Debug, Clone, Copy)]
struct LangSpec {
    canonical: &'static str,
    family: LangFamily,
    keywords: &'static [&'static str],
    types: &'static [&'static str],
    case_insensitive_keywords: bool,
    line_comment: Option<&'static str>,
    alt_line_comment: Option<&'static str>,
    block_comment: Option<(&'static str, &'static str)>,
    supports_backtick_string: bool,
    supports_hash_directive: bool,
}

const JS_TS_KEYWORDS: &[&str] = &[
    "abstract",
    "as",
    "async",
    "await",
    "break",
    "case",
    "catch",
    "class",
    "const",
    "continue",
    "debugger",
    "declare",
    "default",
    "delete",
    "do",
    "else",
    "enum",
    "export",
    "extends",
    "false",
    "finally",
    "for",
    "from",
    "function",
    "get",
    "if",
    "implements",
    "import",
    "in",
    "infer",
    "instanceof",
    "interface",
    "is",
    "keyof",
    "let",
    "module",
    "namespace",
    "new",
    "null",
    "of",
    "override",
    "package",
    "private",
    "protected",
    "public",
    "readonly",
    "return",
    "satisfies",
    "set",
    "static",
    "super",
    "switch",
    "this",
    "throw",
    "true",
    "try",
    "type",
    "typeof",
    "undefined",
    "var",
    "void",
    "while",
    "with",
    "yield",
];

const JS_TS_TYPES: &[&str] = &[
    "any",
    "Array",
    "bigint",
    "boolean",
    "Date",
    "Error",
    "Function",
    "Map",
    "never",
    "number",
    "object",
    "Omit",
    "Partial",
    "Pick",
    "Promise",
    "Readonly",
    "Record",
    "RegExp",
    "Required",
    "Set",
    "string",
    "symbol",
    "Uint8Array",
    "unknown",
    "void",
];

const RUST_KEYWORDS: &[&str] = &[
    "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum", "extern",
    "false", "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub",
    "ref", "return", "self", "Self", "static", "struct", "super", "trait", "true", "type",
    "unsafe", "use", "where", "while",
];

const RUST_TYPES: &[&str] = &[
    "Arc", "bool", "Box", "Cell", "char", "f32", "f64", "HashMap", "HashSet", "i128", "i16", "i32",
    "i64", "i8", "isize", "Option", "Path", "PathBuf", "Rc", "RefCell", "Result", "str", "String",
    "u128", "u16", "u32", "u64", "u8", "usize", "Vec",
];

const GO_KEYWORDS: &[&str] = &[
    "break",
    "case",
    "chan",
    "const",
    "continue",
    "default",
    "defer",
    "else",
    "fallthrough",
    "false",
    "for",
    "func",
    "go",
    "goto",
    "if",
    "import",
    "interface",
    "iota",
    "map",
    "nil",
    "package",
    "range",
    "return",
    "select",
    "struct",
    "switch",
    "true",
    "type",
    "var",
];

const GO_TYPES: &[&str] = &[
    "any",
    "bool",
    "byte",
    "comparable",
    "complex128",
    "complex64",
    "error",
    "float32",
    "float64",
    "int",
    "int16",
    "int32",
    "int64",
    "int8",
    "rune",
    "string",
    "uint",
    "uint16",
    "uint32",
    "uint64",
    "uint8",
    "uintptr",
];

const PYTHON_KEYWORDS: &[&str] = &[
    "and", "as", "assert", "async", "await", "break", "case", "class", "continue", "def", "del",
    "elif", "else", "except", "False", "finally", "for", "from", "global", "if", "import", "in",
    "is", "lambda", "match", "None", "nonlocal", "not", "or", "pass", "raise", "return", "True",
    "try", "while", "with", "yield",
];

const PYTHON_TYPES: &[&str] = &[
    "Any",
    "bool",
    "bytes",
    "Callable",
    "dict",
    "Dict",
    "float",
    "frozenset",
    "int",
    "Iterable",
    "list",
    "List",
    "Mapping",
    "object",
    "Optional",
    "Sequence",
    "set",
    "Set",
    "str",
    "tuple",
    "Tuple",
    "Type",
    "Union",
];

const C_CPP_KEYWORDS: &[&str] = &[
    "alignas",
    "alignof",
    "asm",
    "auto",
    "break",
    "case",
    "catch",
    "class",
    "co_await",
    "co_return",
    "co_yield",
    "concept",
    "const",
    "const_cast",
    "consteval",
    "constexpr",
    "constinit",
    "continue",
    "decltype",
    "default",
    "delete",
    "do",
    "dynamic_cast",
    "else",
    "enum",
    "explicit",
    "export",
    "extern",
    "false",
    "for",
    "friend",
    "goto",
    "if",
    "inline",
    "mutable",
    "namespace",
    "new",
    "noexcept",
    "nullptr",
    "operator",
    "private",
    "protected",
    "public",
    "register",
    "reinterpret_cast",
    "requires",
    "restrict",
    "return",
    "sizeof",
    "static",
    "static_assert",
    "static_cast",
    "struct",
    "switch",
    "template",
    "this",
    "thread_local",
    "throw",
    "true",
    "try",
    "typedef",
    "typeid",
    "typename",
    "union",
    "unsigned",
    "using",
    "virtual",
    "volatile",
    "while",
];

const C_CPP_TYPES: &[&str] = &[
    "bool",
    "char",
    "char16_t",
    "char32_t",
    "char8_t",
    "double",
    "float",
    "int",
    "int16_t",
    "int32_t",
    "int64_t",
    "int8_t",
    "long",
    "map",
    "optional",
    "pair",
    "ptrdiff_t",
    "shared_ptr",
    "short",
    "signed",
    "size_t",
    "span",
    "ssize_t",
    "string",
    "string_view",
    "uint16_t",
    "uint32_t",
    "uint64_t",
    "uint8_t",
    "unique_ptr",
    "vector",
    "void",
    "wchar_t",
];

const JAVA_KOTLIN_KEYWORDS: &[&str] = &[
    "abstract",
    "actual",
    "annotation",
    "as",
    "assert",
    "boolean",
    "break",
    "by",
    "case",
    "catch",
    "class",
    "companion",
    "const",
    "constructor",
    "continue",
    "crossinline",
    "data",
    "default",
    "do",
    "else",
    "enum",
    "expect",
    "extends",
    "external",
    "false",
    "final",
    "finally",
    "for",
    "fun",
    "if",
    "implements",
    "import",
    "in",
    "infix",
    "init",
    "inline",
    "inner",
    "instanceof",
    "interface",
    "internal",
    "is",
    "lateinit",
    "native",
    "new",
    "noinline",
    "null",
    "object",
    "open",
    "operator",
    "out",
    "override",
    "package",
    "private",
    "protected",
    "public",
    "record",
    "reified",
    "return",
    "sealed",
    "static",
    "super",
    "suspend",
    "switch",
    "synchronized",
    "tailrec",
    "this",
    "throw",
    "throws",
    "transient",
    "true",
    "try",
    "typealias",
    "val",
    "var",
    "vararg",
    "volatile",
    "when",
    "where",
    "while",
    "yield",
];

const JAVA_KOTLIN_TYPES: &[&str] = &[
    "Any", "Array", "Boolean", "Byte", "Char", "Double", "Float", "Int", "Integer", "List", "Long",
    "Map", "Nothing", "Object", "Optional", "Set", "Short", "String", "Unit", "Void",
];

const CSHARP_KEYWORDS: &[&str] = &[
    "abstract",
    "as",
    "async",
    "await",
    "base",
    "break",
    "case",
    "catch",
    "checked",
    "class",
    "const",
    "continue",
    "default",
    "delegate",
    "do",
    "else",
    "enum",
    "event",
    "explicit",
    "extern",
    "false",
    "finally",
    "fixed",
    "for",
    "foreach",
    "goto",
    "if",
    "implicit",
    "in",
    "init",
    "interface",
    "internal",
    "is",
    "lock",
    "namespace",
    "new",
    "null",
    "operator",
    "out",
    "override",
    "params",
    "partial",
    "private",
    "protected",
    "public",
    "readonly",
    "record",
    "ref",
    "required",
    "return",
    "sealed",
    "sizeof",
    "stackalloc",
    "static",
    "struct",
    "switch",
    "this",
    "throw",
    "true",
    "try",
    "typeof",
    "unchecked",
    "unsafe",
    "using",
    "var",
    "virtual",
    "volatile",
    "when",
    "where",
    "while",
    "yield",
];

const CSHARP_TYPES: &[&str] = &[
    "bool",
    "byte",
    "char",
    "decimal",
    "Dictionary",
    "double",
    "dynamic",
    "float",
    "IEnumerable",
    "int",
    "List",
    "long",
    "nint",
    "nuint",
    "object",
    "sbyte",
    "short",
    "Span",
    "string",
    "Task",
    "uint",
    "ulong",
    "ushort",
    "void",
];

const SWIFT_KEYWORDS: &[&str] = &[
    "actor",
    "any",
    "as",
    "associatedtype",
    "async",
    "await",
    "break",
    "case",
    "catch",
    "class",
    "continue",
    "default",
    "defer",
    "deinit",
    "do",
    "else",
    "enum",
    "extension",
    "fallthrough",
    "false",
    "fileprivate",
    "for",
    "func",
    "guard",
    "if",
    "import",
    "in",
    "indirect",
    "infix",
    "init",
    "inout",
    "internal",
    "is",
    "isolated",
    "let",
    "mutating",
    "nil",
    "nonisolated",
    "nonmutating",
    "open",
    "operator",
    "optional",
    "override",
    "precedencegroup",
    "prefix",
    "private",
    "protocol",
    "public",
    "repeat",
    "required",
    "rethrows",
    "return",
    "self",
    "Self",
    "sending",
    "some",
    "static",
    "struct",
    "subscript",
    "super",
    "switch",
    "throw",
    "throws",
    "true",
    "try",
    "typealias",
    "unowned",
    "var",
    "weak",
    "where",
    "while",
];

const SWIFT_TYPES: &[&str] = &[
    "Any",
    "AnyObject",
    "Array",
    "Bool",
    "Character",
    "Data",
    "Date",
    "Dictionary",
    "Double",
    "Error",
    "Float",
    "Int",
    "Int32",
    "Int64",
    "Optional",
    "Result",
    "Set",
    "String",
    "Task",
    "UInt",
    "UUID",
    "Void",
];

const RUBY_KEYWORDS: &[&str] = &[
    "alias",
    "and",
    "begin",
    "break",
    "case",
    "class",
    "def",
    "defined?",
    "do",
    "else",
    "elsif",
    "end",
    "ensure",
    "false",
    "for",
    "if",
    "in",
    "module",
    "next",
    "nil",
    "not",
    "or",
    "redo",
    "require",
    "require_relative",
    "rescue",
    "retry",
    "return",
    "self",
    "super",
    "then",
    "true",
    "undef",
    "unless",
    "until",
    "when",
    "while",
    "yield",
];

const PHP_KEYWORDS: &[&str] = &[
    "abstract",
    "and",
    "array",
    "as",
    "break",
    "callable",
    "case",
    "catch",
    "class",
    "clone",
    "const",
    "continue",
    "declare",
    "default",
    "do",
    "echo",
    "else",
    "elseif",
    "empty",
    "enum",
    "extends",
    "false",
    "final",
    "finally",
    "fn",
    "for",
    "foreach",
    "function",
    "global",
    "goto",
    "if",
    "implements",
    "include",
    "include_once",
    "instanceof",
    "interface",
    "isset",
    "match",
    "namespace",
    "new",
    "null",
    "or",
    "print",
    "private",
    "protected",
    "public",
    "readonly",
    "require",
    "require_once",
    "return",
    "static",
    "switch",
    "throw",
    "trait",
    "true",
    "try",
    "unset",
    "use",
    "var",
    "while",
    "xor",
    "yield",
];

const SHELL_KEYWORDS: &[&str] = &[
    "break", "case", "continue", "do", "done", "elif", "else", "esac", "eval", "exec", "exit",
    "export", "fi", "for", "function", "if", "in", "local", "readonly", "return", "select", "set",
    "shift", "source", "then", "trap", "unset", "until", "while",
];

const SQL_KEYWORDS: &[&str] = &[
    "add",
    "all",
    "alter",
    "and",
    "as",
    "asc",
    "begin",
    "between",
    "by",
    "cascade",
    "case",
    "cast",
    "check",
    "coalesce",
    "column",
    "commit",
    "conflict",
    "constraint",
    "create",
    "cross",
    "current_timestamp",
    "default",
    "delete",
    "desc",
    "distinct",
    "do",
    "drop",
    "else",
    "end",
    "except",
    "exists",
    "explain",
    "false",
    "foreign",
    "from",
    "full",
    "group",
    "having",
    "if",
    "ilike",
    "in",
    "index",
    "inner",
    "insert",
    "intersect",
    "into",
    "is",
    "join",
    "key",
    "left",
    "like",
    "limit",
    "not",
    "null",
    "offset",
    "on",
    "or",
    "order",
    "outer",
    "over",
    "partition",
    "primary",
    "recursive",
    "references",
    "replace",
    "returning",
    "right",
    "rollback",
    "select",
    "set",
    "table",
    "temp",
    "temporary",
    "then",
    "transaction",
    "trigger",
    "true",
    "union",
    "unique",
    "update",
    "using",
    "values",
    "view",
    "when",
    "where",
    "window",
    "with",
];

const SQL_TYPES: &[&str] = &[
    "bigint",
    "blob",
    "boolean",
    "bytea",
    "char",
    "date",
    "decimal",
    "double",
    "float",
    "int",
    "integer",
    "json",
    "jsonb",
    "numeric",
    "real",
    "serial",
    "smallint",
    "text",
    "time",
    "timestamp",
    "timestamptz",
    "uuid",
    "varchar",
];

const PROTOBUF_KEYWORDS: &[&str] = &[
    "edition",
    "enum",
    "extend",
    "extensions",
    "false",
    "group",
    "import",
    "map",
    "max",
    "message",
    "oneof",
    "option",
    "optional",
    "package",
    "public",
    "repeated",
    "required",
    "reserved",
    "returns",
    "rpc",
    "service",
    "stream",
    "syntax",
    "to",
    "true",
    "weak",
];

const PROTOBUF_TYPES: &[&str] = &[
    "bool", "bytes", "double", "fixed32", "fixed64", "float", "int32", "int64", "sfixed32",
    "sfixed64", "sint32", "sint64", "string", "uint32", "uint64",
];

const GRAPHQL_KEYWORDS: &[&str] = &[
    "directive",
    "enum",
    "extend",
    "false",
    "fragment",
    "implements",
    "input",
    "interface",
    "mutation",
    "null",
    "on",
    "query",
    "repeatable",
    "scalar",
    "schema",
    "subscription",
    "true",
    "type",
    "union",
];

const GRAPHQL_TYPES: &[&str] = &["Boolean", "Float", "ID", "Int", "String"];

const DOCKERFILE_KEYWORDS: &[&str] = &[
    "ADD",
    "ARG",
    "AS",
    "CMD",
    "COPY",
    "ENTRYPOINT",
    "ENV",
    "EXPOSE",
    "FROM",
    "HEALTHCHECK",
    "LABEL",
    "MAINTAINER",
    "ONBUILD",
    "RUN",
    "SHELL",
    "STOPSIGNAL",
    "USER",
    "VOLUME",
    "WORKDIR",
];

const HCL_KEYWORDS: &[&str] = &[
    "data",
    "dynamic",
    "false",
    "for",
    "for_each",
    "if",
    "in",
    "lifecycle",
    "locals",
    "module",
    "null",
    "output",
    "provider",
    "resource",
    "terraform",
    "true",
    "variable",
];

const FUNCTIONAL_KEYWORDS: &[&str] = &[
    "and",
    "as",
    "begin",
    "case",
    "class",
    "cond",
    "data",
    "def",
    "defmodule",
    "defp",
    "defstruct",
    "deriving",
    "do",
    "else",
    "end",
    "exception",
    "false",
    "fn",
    "fun",
    "function",
    "if",
    "import",
    "in",
    "infix",
    "infixl",
    "infixr",
    "instance",
    "let",
    "match",
    "module",
    "newtype",
    "nil",
    "not",
    "of",
    "open",
    "or",
    "quote",
    "rec",
    "receive",
    "require",
    "sig",
    "struct",
    "then",
    "true",
    "try",
    "type",
    "unless",
    "use",
    "val",
    "when",
    "where",
    "with",
];

const LUA_KEYWORDS: &[&str] = &[
    "and", "break", "do", "else", "elseif", "end", "false", "for", "function", "goto", "if", "in",
    "local", "nil", "not", "or", "repeat", "return", "then", "true", "until", "while",
];

const ZIG_KEYWORDS: &[&str] = &[
    "addrspace",
    "align",
    "allowzero",
    "and",
    "anyframe",
    "anytype",
    "asm",
    "async",
    "await",
    "break",
    "callconv",
    "catch",
    "comptime",
    "const",
    "continue",
    "defer",
    "else",
    "enum",
    "errdefer",
    "error",
    "export",
    "extern",
    "false",
    "fn",
    "for",
    "if",
    "inline",
    "linksection",
    "noalias",
    "noinline",
    "nosuspend",
    "null",
    "opaque",
    "or",
    "orelse",
    "packed",
    "pub",
    "resume",
    "return",
    "struct",
    "suspend",
    "switch",
    "test",
    "threadlocal",
    "true",
    "try",
    "undefined",
    "union",
    "unreachable",
    "var",
    "volatile",
    "while",
];

const SOLIDITY_KEYWORDS: &[&str] = &[
    "abstract",
    "anonymous",
    "as",
    "assembly",
    "break",
    "calldata",
    "constant",
    "constructor",
    "continue",
    "contract",
    "delete",
    "do",
    "else",
    "emit",
    "enum",
    "error",
    "event",
    "external",
    "fallback",
    "false",
    "for",
    "function",
    "if",
    "immutable",
    "import",
    "indexed",
    "interface",
    "internal",
    "is",
    "library",
    "mapping",
    "memory",
    "modifier",
    "new",
    "override",
    "payable",
    "pragma",
    "private",
    "public",
    "pure",
    "receive",
    "return",
    "returns",
    "revert",
    "storage",
    "struct",
    "true",
    "try",
    "type",
    "unchecked",
    "using",
    "view",
    "virtual",
    "while",
];

const YAML_TOML_LITERALS: &[&str] = &["true", "false", "null", "yes", "no", "on", "off"];

const MAKEFILE_KEYWORDS: &[&str] = &[
    "define", "else", "endef", "endif", "export", "ifdef", "ifeq", "ifndef", "ifneq", "include",
    "override", "private", "sinclude", "undefine", "unexport", "vpath",
];

/// Full catalog of 100+ supported language identifiers and extensions.
pub const SUPPORTED_LANGUAGES: &[&str] = &[
    // Web & JS/TS ecosystem
    "typescript",
    "ts",
    "tsx",
    "mts",
    "cts",
    "javascript",
    "js",
    "jsx",
    "mjs",
    "cjs",
    "svelte",
    "vue",
    "astro",
    "html",
    "htm",
    "xhtml",
    "xml",
    "svg",
    "plist",
    "xsd",
    "xsl",
    "csproj",
    "pom",
    "css",
    "scss",
    "sass",
    "less",
    "styl",
    "stylus",
    // Systems & native
    "rust",
    "rs",
    "c",
    "h",
    "cpp",
    "c++",
    "cc",
    "cxx",
    "hpp",
    "hxx",
    "hh",
    "ipp",
    "objc",
    "objective-c",
    "m",
    "mm",
    "zig",
    "nim",
    "d",
    "odin",
    "vlang",
    "cuda",
    "cu",
    "cuh",
    "glsl",
    "vert",
    "frag",
    "comp",
    "wgsl",
    "hlsl",
    "metal",
    "asm",
    "s",
    "nasm",
    "wat",
    "wast",
    // Backend & general purpose
    "go",
    "golang",
    "python",
    "py",
    "pyw",
    "pyi",
    "starlark",
    "bzl",
    "bazel",
    "java",
    "kotlin",
    "kt",
    "kts",
    "scala",
    "sc",
    "groovy",
    "gradle",
    "csharp",
    "cs",
    "fsharp",
    "fs",
    "fsx",
    "vb",
    "swift",
    "dart",
    "ruby",
    "rb",
    "rake",
    "gemspec",
    "crystal",
    "cr",
    "php",
    "phtml",
    "perl",
    "pl",
    "pm",
    "lua",
    "tcl",
    "awk",
    "elixir",
    "ex",
    "exs",
    "erlang",
    "erl",
    "hrl",
    "haskell",
    "hs",
    "ocaml",
    "ml",
    "mli",
    "rescript",
    "res",
    "clojure",
    "clj",
    "cljs",
    "edn",
    "lisp",
    "el",
    "scheme",
    "scm",
    "racket",
    "rkt",
    "julia",
    "jl",
    "r",
    "matlab",
    "fortran",
    "f90",
    "f95",
    "pascal",
    "pas",
    "ada",
    "prolog",
    // Shell & automation
    "shell",
    "sh",
    "bash",
    "zsh",
    "fish",
    "ksh",
    "powershell",
    "ps1",
    "psm1",
    "batch",
    "bat",
    "cmd",
    // Data, query & schema
    "sql",
    "psql",
    "mysql",
    "sqlite",
    "plsql",
    "protobuf",
    "proto",
    "graphql",
    "gql",
    "thrift",
    "prisma",
    "capnp",
    "fbs",
    "avro",
    "json",
    "jsonc",
    "json5",
    "jsonl",
    "ndjson",
    "yaml",
    "yml",
    "toml",
    "ini",
    "cfg",
    "conf",
    "env",
    "dotenv",
    "properties",
    "hcl",
    "tf",
    "tfvars",
    "terraform",
    "nix",
    "cue",
    "dhall",
    "jsonnet",
    "kdl",
    "ron",
    // Infra, build & docs
    "dockerfile",
    "containerfile",
    "makefile",
    "mk",
    "cmake",
    "justfile",
    "just",
    "nginx",
    "caddyfile",
    "markdown",
    "md",
    "mdx",
    "rst",
    "asciidoc",
    "adoc",
    "org",
    "latex",
    "tex",
    "bib",
    "diff",
    "patch",
    "solidity",
    "sol",
    "move",
    "cairo",
    "verilog",
    "sv",
    "vhdl",
];

pub(crate) fn normalize_language(raw: &str) -> String {
    let trimmed = raw.trim().to_ascii_lowercase();
    // Strip path prefix or leading dot if a filename/extension was passed.
    let base = trimmed.rsplit('/').next().unwrap_or(&trimmed);
    let base = base.rsplit('\\').next().unwrap_or(base);
    if matches!(
        base,
        "dockerfile"
            | "containerfile"
            | "makefile"
            | "gnumakefile"
            | "justfile"
            | "cmakelists.txt"
            | "caddyfile"
    ) {
        if base == "cmakelists.txt" {
            return "cmake".to_string();
        }
        if base == "gnumakefile" {
            return "makefile".to_string();
        }
        return base.to_string();
    }
    if let Some(after_dot) = base.rsplit_once('.').map(|(_, ext)| ext) {
        if !after_dot.is_empty() {
            return after_dot.to_string();
        }
    }
    base.trim_start_matches('.').to_string()
}

fn resolve_spec(language: &str) -> Option<LangSpec> {
    let key = normalize_language(language);
    let spec = match key.as_str() {
        "typescript" | "ts" | "tsx" | "mts" | "cts" | "javascript" | "js" | "jsx" | "mjs"
        | "cjs" | "dart" => LangSpec {
            canonical: "typescript",
            family: LangFamily::JsLike,
            keywords: JS_TS_KEYWORDS,
            types: JS_TS_TYPES,
            case_insensitive_keywords: false,
            line_comment: Some("//"),
            alt_line_comment: None,
            block_comment: Some(("/*", "*/")),
            supports_backtick_string: true,
            supports_hash_directive: false,
        },
        "svelte" | "vue" | "astro" => LangSpec {
            canonical: "svelte",
            family: LangFamily::SvelteVue,
            keywords: JS_TS_KEYWORDS,
            types: JS_TS_TYPES,
            case_insensitive_keywords: false,
            line_comment: Some("//"),
            alt_line_comment: None,
            block_comment: Some(("/*", "*/")),
            supports_backtick_string: true,
            supports_hash_directive: false,
        },
        "html" | "htm" | "xhtml" | "xml" | "svg" | "plist" | "xsd" | "xsl" | "csproj" | "pom" => {
            LangSpec {
                canonical: "html",
                family: LangFamily::HtmlXml,
                keywords: &[],
                types: &[],
                case_insensitive_keywords: false,
                line_comment: None,
                alt_line_comment: None,
                block_comment: Some(("<!--", "-->")),
                supports_backtick_string: false,
                supports_hash_directive: false,
            }
        }
        "css" | "scss" | "sass" | "less" | "styl" | "stylus" => LangSpec {
            canonical: "css",
            family: LangFamily::Css,
            keywords: &[
                "and",
                "from",
                "important",
                "not",
                "only",
                "or",
                "to",
                "initial",
                "inherit",
                "unset",
                "revert",
                "none",
                "auto",
            ],
            types: &[],
            case_insensitive_keywords: true,
            line_comment: Some("//"),
            alt_line_comment: None,
            block_comment: Some(("/*", "*/")),
            supports_backtick_string: false,
            supports_hash_directive: false,
        },
        "rust" | "rs" | "move" | "cairo" => LangSpec {
            canonical: "rust",
            family: LangFamily::Rust,
            keywords: RUST_KEYWORDS,
            types: RUST_TYPES,
            case_insensitive_keywords: false,
            line_comment: Some("//"),
            alt_line_comment: None,
            block_comment: Some(("/*", "*/")),
            supports_backtick_string: false,
            supports_hash_directive: false,
        },
        "go" | "golang" => LangSpec {
            canonical: "go",
            family: LangFamily::Go,
            keywords: GO_KEYWORDS,
            types: GO_TYPES,
            case_insensitive_keywords: false,
            line_comment: Some("//"),
            alt_line_comment: None,
            block_comment: Some(("/*", "*/")),
            supports_backtick_string: true,
            supports_hash_directive: false,
        },
        "python" | "py" | "pyw" | "pyi" | "starlark" | "bzl" | "bazel" | "nim" => LangSpec {
            canonical: "python",
            family: LangFamily::Python,
            keywords: PYTHON_KEYWORDS,
            types: PYTHON_TYPES,
            case_insensitive_keywords: false,
            line_comment: Some("#"),
            alt_line_comment: None,
            block_comment: None,
            supports_backtick_string: false,
            supports_hash_directive: false,
        },
        "c" | "h" | "cpp" | "c++" | "cc" | "cxx" | "hpp" | "hxx" | "hh" | "ipp" | "objc"
        | "objective-c" | "m" | "mm" | "cuda" | "cu" | "cuh" | "glsl" | "vert" | "frag"
        | "comp" | "wgsl" | "hlsl" | "metal" | "d" | "odin" | "vlang" | "verilog" | "sv" => {
            LangSpec {
                canonical: "cpp",
                family: LangFamily::CLike,
                keywords: C_CPP_KEYWORDS,
                types: C_CPP_TYPES,
                case_insensitive_keywords: false,
                line_comment: Some("//"),
                alt_line_comment: None,
                block_comment: Some(("/*", "*/")),
                supports_backtick_string: false,
                supports_hash_directive: true,
            }
        }
        "zig" => LangSpec {
            canonical: "zig",
            family: LangFamily::CLike,
            keywords: ZIG_KEYWORDS,
            types: RUST_TYPES,
            case_insensitive_keywords: false,
            line_comment: Some("//"),
            alt_line_comment: None,
            block_comment: None,
            supports_backtick_string: false,
            supports_hash_directive: false,
        },
        "solidity" | "sol" => LangSpec {
            canonical: "solidity",
            family: LangFamily::CLike,
            keywords: SOLIDITY_KEYWORDS,
            types: &[
                "address", "bool", "bytes", "bytes32", "int", "int256", "string", "uint",
                "uint256", "uint8",
            ],
            case_insensitive_keywords: false,
            line_comment: Some("//"),
            alt_line_comment: None,
            block_comment: Some(("/*", "*/")),
            supports_backtick_string: false,
            supports_hash_directive: false,
        },
        "java" | "kotlin" | "kt" | "kts" | "scala" | "sc" | "groovy" | "gradle" => LangSpec {
            canonical: "java",
            family: LangFamily::Jvm,
            keywords: JAVA_KOTLIN_KEYWORDS,
            types: JAVA_KOTLIN_TYPES,
            case_insensitive_keywords: false,
            line_comment: Some("//"),
            alt_line_comment: None,
            block_comment: Some(("/*", "*/")),
            supports_backtick_string: false,
            supports_hash_directive: false,
        },
        "csharp" | "cs" => LangSpec {
            canonical: "csharp",
            family: LangFamily::CSharp,
            keywords: CSHARP_KEYWORDS,
            types: CSHARP_TYPES,
            case_insensitive_keywords: false,
            line_comment: Some("//"),
            alt_line_comment: None,
            block_comment: Some(("/*", "*/")),
            supports_backtick_string: false,
            supports_hash_directive: true,
        },
        "vb" => LangSpec {
            canonical: "vb",
            family: LangFamily::CSharp,
            keywords: &[
                "addhandler",
                "addressof",
                "alias",
                "and",
                "andalso",
                "as",
                "async",
                "await",
                "byref",
                "byval",
                "call",
                "case",
                "catch",
                "class",
                "const",
                "continue",
                "dim",
                "do",
                "each",
                "else",
                "elseif",
                "end",
                "enum",
                "exit",
                "false",
                "finally",
                "for",
                "friend",
                "function",
                "get",
                "goto",
                "handles",
                "if",
                "implements",
                "imports",
                "in",
                "inherits",
                "interface",
                "is",
                "isnot",
                "let",
                "loop",
                "me",
                "mod",
                "module",
                "mustinherit",
                "mustoverride",
                "mybase",
                "myclass",
                "namespace",
                "new",
                "next",
                "not",
                "nothing",
                "of",
                "on",
                "operator",
                "option",
                "optional",
                "or",
                "orelse",
                "overloads",
                "overridable",
                "overrides",
                "paramarray",
                "partial",
                "private",
                "property",
                "protected",
                "public",
                "raiseevent",
                "readonly",
                "redim",
                "rem",
                "return",
                "select",
                "set",
                "shadows",
                "shared",
                "static",
                "step",
                "structure",
                "sub",
                "synclock",
                "then",
                "throw",
                "to",
                "true",
                "try",
                "typeof",
                "using",
                "wend",
                "when",
                "while",
                "with",
                "withevents",
                "writeonly",
                "xor",
                "yield",
            ],
            types: &[
                "boolean", "byte", "char", "date", "decimal", "double", "integer", "long",
                "object", "sbyte", "short", "single", "string", "uinteger", "ulong", "ushort",
            ],
            case_insensitive_keywords: true,
            line_comment: Some("'"),
            alt_line_comment: None,
            block_comment: None,
            supports_backtick_string: false,
            supports_hash_directive: true,
        },
        "swift" => LangSpec {
            canonical: "swift",
            family: LangFamily::Swift,
            keywords: SWIFT_KEYWORDS,
            types: SWIFT_TYPES,
            case_insensitive_keywords: false,
            line_comment: Some("//"),
            alt_line_comment: None,
            block_comment: Some(("/*", "*/")),
            supports_backtick_string: false,
            supports_hash_directive: true,
        },
        "ruby" | "rb" | "rake" | "gemspec" | "crystal" | "cr" | "r" | "julia" | "jl" | "tcl"
        | "awk" => LangSpec {
            canonical: "ruby",
            family: LangFamily::Ruby,
            keywords: RUBY_KEYWORDS,
            types: &[],
            case_insensitive_keywords: false,
            line_comment: Some("#"),
            alt_line_comment: None,
            block_comment: None,
            supports_backtick_string: true,
            supports_hash_directive: false,
        },
        "perl" | "pl" | "pm" => LangSpec {
            canonical: "perl",
            family: LangFamily::Ruby,
            keywords: &[
                "and", "cmp", "continue", "default", "do", "else", "elsif", "eq", "eval", "for",
                "foreach", "ge", "given", "goto", "gt", "if", "last", "le", "local", "lt", "my",
                "ne", "next", "no", "not", "or", "our", "package", "print", "redo", "require",
                "return", "say", "state", "sub", "undef", "unless", "until", "use", "when",
                "while", "xor",
            ],
            types: &[],
            case_insensitive_keywords: false,
            line_comment: Some("#"),
            alt_line_comment: None,
            block_comment: None,
            supports_backtick_string: true,
            supports_hash_directive: false,
        },
        "php" | "phtml" => LangSpec {
            canonical: "php",
            family: LangFamily::Php,
            keywords: PHP_KEYWORDS,
            types: &[
                "array", "bool", "callable", "float", "int", "iterable", "mixed", "never",
                "object", "string", "void",
            ],
            case_insensitive_keywords: false,
            line_comment: Some("//"),
            alt_line_comment: Some("#"),
            block_comment: Some(("/*", "*/")),
            supports_backtick_string: true,
            supports_hash_directive: false,
        },
        "shell" | "sh" | "bash" | "zsh" | "fish" | "ksh" | "powershell" | "ps1" | "psm1"
        | "batch" | "bat" | "cmd" | "nginx" | "caddyfile" => LangSpec {
            canonical: "shell",
            family: LangFamily::Shell,
            keywords: SHELL_KEYWORDS,
            types: &[],
            case_insensitive_keywords: false,
            line_comment: Some("#"),
            alt_line_comment: None,
            block_comment: None,
            supports_backtick_string: true,
            supports_hash_directive: false,
        },
        "sql" | "psql" | "mysql" | "sqlite" | "plsql" => LangSpec {
            canonical: "sql",
            family: LangFamily::Sql,
            keywords: SQL_KEYWORDS,
            types: SQL_TYPES,
            case_insensitive_keywords: true,
            line_comment: Some("--"),
            alt_line_comment: None,
            block_comment: Some(("/*", "*/")),
            supports_backtick_string: true,
            supports_hash_directive: false,
        },
        "protobuf" | "proto" | "thrift" | "prisma" | "capnp" | "fbs" | "avro" => LangSpec {
            canonical: "protobuf",
            family: LangFamily::Protobuf,
            keywords: PROTOBUF_KEYWORDS,
            types: PROTOBUF_TYPES,
            case_insensitive_keywords: false,
            line_comment: Some("//"),
            alt_line_comment: Some("#"),
            block_comment: Some(("/*", "*/")),
            supports_backtick_string: false,
            supports_hash_directive: false,
        },
        "graphql" | "gql" => LangSpec {
            canonical: "graphql",
            family: LangFamily::GraphQl,
            keywords: GRAPHQL_KEYWORDS,
            types: GRAPHQL_TYPES,
            case_insensitive_keywords: false,
            line_comment: Some("#"),
            alt_line_comment: None,
            block_comment: None,
            supports_backtick_string: false,
            supports_hash_directive: false,
        },
        "json" | "jsonc" | "json5" | "jsonl" | "ndjson" | "ron" => LangSpec {
            canonical: "json",
            family: LangFamily::Json,
            keywords: &["true", "false", "null"],
            types: &[],
            case_insensitive_keywords: false,
            line_comment: Some("//"),
            alt_line_comment: None,
            block_comment: Some(("/*", "*/")),
            supports_backtick_string: false,
            supports_hash_directive: false,
        },
        "yaml" | "yml" => LangSpec {
            canonical: "yaml",
            family: LangFamily::Yaml,
            keywords: YAML_TOML_LITERALS,
            types: &[],
            case_insensitive_keywords: true,
            line_comment: Some("#"),
            alt_line_comment: None,
            block_comment: None,
            supports_backtick_string: false,
            supports_hash_directive: false,
        },
        "toml" | "ini" | "cfg" | "conf" | "env" | "dotenv" | "properties" => LangSpec {
            canonical: "toml",
            family: LangFamily::TomlIni,
            keywords: &["true", "false"],
            types: &[],
            case_insensitive_keywords: false,
            line_comment: Some("#"),
            alt_line_comment: Some(";"),
            block_comment: None,
            supports_backtick_string: false,
            supports_hash_directive: false,
        },
        "dockerfile" | "containerfile" => LangSpec {
            canonical: "dockerfile",
            family: LangFamily::Dockerfile,
            keywords: DOCKERFILE_KEYWORDS,
            types: &[],
            case_insensitive_keywords: true,
            line_comment: Some("#"),
            alt_line_comment: None,
            block_comment: None,
            supports_backtick_string: false,
            supports_hash_directive: false,
        },
        "makefile" | "mk" | "cmake" | "justfile" | "just" => LangSpec {
            canonical: "makefile",
            family: LangFamily::Makefile,
            keywords: MAKEFILE_KEYWORDS,
            types: &[],
            case_insensitive_keywords: false,
            line_comment: Some("#"),
            alt_line_comment: None,
            block_comment: None,
            supports_backtick_string: false,
            supports_hash_directive: false,
        },
        "hcl" | "tf" | "tfvars" | "terraform" | "nix" | "cue" | "dhall" | "jsonnet" | "kdl" => {
            LangSpec {
                canonical: "hcl",
                family: LangFamily::Hcl,
                keywords: HCL_KEYWORDS,
                types: &[
                    "string", "number", "bool", "list", "map", "set", "object", "any",
                ],
                case_insensitive_keywords: false,
                line_comment: Some("#"),
                alt_line_comment: Some("//"),
                block_comment: Some(("/*", "*/")),
                supports_backtick_string: false,
                supports_hash_directive: false,
            }
        }
        "markdown" | "md" | "mdx" | "rst" | "asciidoc" | "adoc" | "org" => LangSpec {
            canonical: "markdown",
            family: LangFamily::Markdown,
            keywords: &[],
            types: &[],
            case_insensitive_keywords: false,
            line_comment: None,
            alt_line_comment: None,
            block_comment: Some(("<!--", "-->")),
            supports_backtick_string: true,
            supports_hash_directive: false,
        },
        "latex" | "tex" | "bib" => LangSpec {
            canonical: "latex",
            family: LangFamily::LaTeX,
            keywords: &[],
            types: &[],
            case_insensitive_keywords: false,
            line_comment: Some("%"),
            alt_line_comment: None,
            block_comment: None,
            supports_backtick_string: false,
            supports_hash_directive: false,
        },
        "diff" | "patch" => LangSpec {
            canonical: "diff",
            family: LangFamily::Diff,
            keywords: &[],
            types: &[],
            case_insensitive_keywords: false,
            line_comment: None,
            alt_line_comment: None,
            block_comment: None,
            supports_backtick_string: false,
            supports_hash_directive: false,
        },
        "elixir" | "ex" | "exs" | "erlang" | "erl" | "hrl" | "haskell" | "hs" | "ocaml" | "ml"
        | "mli" | "fsharp" | "fs" | "fsx" | "rescript" | "res" | "clojure" | "clj" | "cljs"
        | "edn" | "lisp" | "el" | "scheme" | "scm" | "racket" | "rkt" | "prolog" | "pascal"
        | "pas" | "ada" | "vhdl" | "fortran" | "f90" | "f95" | "matlab" => LangSpec {
            canonical: "functional",
            family: LangFamily::Functional,
            keywords: FUNCTIONAL_KEYWORDS,
            types: &[
                "Int", "String", "Bool", "Float", "Char", "IO", "Maybe", "Either", "List",
            ],
            case_insensitive_keywords: false,
            line_comment: match key.as_str() {
                "elixir" | "ex" | "exs" => Some("#"),
                "clojure" | "clj" | "cljs" | "edn" | "lisp" | "el" | "scheme" | "scm"
                | "racket" | "rkt" => Some(";"),
                "erlang" | "erl" | "hrl" | "prolog" | "matlab" => Some("%"),
                "fortran" | "f90" | "f95" => Some("!"),
                _ => Some("--"),
            },
            alt_line_comment: Some("//"),
            block_comment: Some(("/*", "*/")),
            supports_backtick_string: false,
            supports_hash_directive: false,
        },
        "lua" => LangSpec {
            canonical: "lua",
            family: LangFamily::Lua,
            keywords: LUA_KEYWORDS,
            types: &[],
            case_insensitive_keywords: false,
            line_comment: Some("--"),
            alt_line_comment: None,
            block_comment: Some(("--[[", "]]")),
            supports_backtick_string: false,
            supports_hash_directive: false,
        },
        "asm" | "s" | "nasm" | "wat" | "wast" => LangSpec {
            canonical: "asm",
            family: LangFamily::Asm,
            keywords: &[
                "mov", "add", "sub", "mul", "div", "cmp", "jmp", "je", "jne", "jg", "jl", "call",
                "ret", "push", "pop", "lea", "xor", "and", "or", "nop", "syscall", "section",
                "global", "extern", "module", "func", "param", "result", "local", "memory",
            ],
            types: &[
                "i32", "i64", "f32", "f64", "rax", "rbx", "rcx", "rdx", "rsp", "rbp",
            ],
            case_insensitive_keywords: true,
            line_comment: Some(";"),
            alt_line_comment: Some("#"),
            block_comment: Some(("/*", "*/")),
            supports_backtick_string: false,
            supports_hash_directive: false,
        },
        _ => return None,
    };
    Some(spec)
}

/// Returns the normalized canonical language family name for `language`, if supported.
pub fn canonical_language(language: &str) -> Option<&'static str> {
    if language.is_empty() {
        return None;
    }
    let key = normalize_language(language);
    if key.is_empty() || key.len() > MAX_LANGUAGE_LEN {
        return None;
    }
    resolve_spec(&key).map(|spec| spec.canonical)
}

/// Whether the pure-Rust 29-family fallback lexer recognizes `language`.
pub(crate) fn supports_lexer(language: &str) -> bool {
    resolve_spec(language).is_some()
}

/// Highlights `code` using only the pure-Rust 29-family fallback lexer.
///
/// Returns `Ok(None)` when `language` is not covered by the fallback lexer so
/// the caller can fall through to `syntect`. Returns `Err(...)` when the
/// document exceeds [`MAX_EMITTED_SPANS`] so truncated spans never appear
/// complete.
pub(crate) fn highlight_with_lexer(
    language: &str,
    code: &str,
) -> Result<Option<Vec<SyntaxHighlightSpan>>, String> {
    let Some(spec) = resolve_spec(language) else {
        return Ok(None);
    };
    lex_document(spec, code).map(Some)
}

/// Whether MarkDev tree-sitter, the pure-Rust fallback lexer, or `syntect` supports `language`.
pub fn supports_language(language: &str) -> bool {
    if language.is_empty() {
        return false;
    }
    crate::syntax::supports(language) || resolve_spec(language).is_some()
}

/// Highlights `code` in `language`, preferring MarkDev's tree-sitter grammars,
/// then the 29-family pure-Rust fallback lexer, and finally `syntect`.
pub fn highlight_with_fallback(
    language: &str,
    code: &str,
) -> Result<Vec<SyntaxHighlightSpan>, String> {
    crate::syntax::highlight(language, code)
}

struct Utf16Index {
    /// Byte offset -> UTF-16 code unit offset for every char boundary? Instead,
    /// track incremental UTF-16 offset directly while advancing byte cursor.
    pos_byte: usize,
    pos_u16: u32,
}

impl Utf16Index {
    fn new() -> Self {
        Self {
            pos_byte: 0,
            pos_u16: 0,
        }
    }

    fn advance_to(&mut self, code: &str, target_byte: usize) -> u32 {
        debug_assert!(target_byte >= self.pos_byte);
        let slice = &code[self.pos_byte..target_byte];
        let delta: u32 = slice.chars().map(|c| c.len_utf16() as u32).sum();
        self.pos_byte = target_byte;
        self.pos_u16 += delta;
        self.pos_u16
    }
}

fn push_span(
    spans: &mut Vec<SyntaxHighlightSpan>,
    idx: &mut Utf16Index,
    code: &str,
    start_byte: usize,
    end_byte: usize,
    kind: &'static str,
) -> Result<(), String> {
    if end_byte <= start_byte {
        return Ok(());
    }
    if spans.len() >= MAX_EMITTED_SPANS {
        return Err("highlighted spans exceed maximum span limit".into());
    }
    let start = idx.advance_to(code, start_byte);
    let end = idx.advance_to(code, end_byte);
    if end > start {
        spans.push(SyntaxHighlightSpan {
            start,
            end,
            kind: kind.to_string(),
        });
    }
    Ok(())
}

fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_' || b == b'$'
}

fn is_ident_continue(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$'
}

fn keyword_matches(spec: LangSpec, word: &str) -> bool {
    if spec.case_insensitive_keywords {
        spec.keywords.iter().any(|kw| kw.eq_ignore_ascii_case(word))
    } else {
        spec.keywords.contains(&word)
    }
}

fn type_matches(spec: LangSpec, word: &str) -> bool {
    if spec.case_insensitive_keywords {
        spec.types.iter().any(|t| t.eq_ignore_ascii_case(word))
    } else {
        spec.types.contains(&word)
    }
}

fn is_pascal_type(word: &str) -> bool {
    let mut chars = word.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_uppercase() {
        return false;
    }
    // Avoid classifying ALL_CAPS constants as types unless single-letter generic?
    let has_lower = chars.clone().any(|c| c.is_ascii_lowercase());
    has_lower && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn lex_diff(code: &str) -> Result<Vec<SyntaxHighlightSpan>, String> {
    let mut spans = Vec::new();
    let mut idx = Utf16Index::new();
    let mut offset = 0usize;
    for line in code.split('\n') {
        let len = line.len();
        if len > 0 {
            let kind = if line.starts_with("+++")
                || line.starts_with("---")
                || line.starts_with("diff ")
            {
                Some("keyword")
            } else if line.starts_with("@@") {
                Some("type")
            } else if line.starts_with('+') {
                Some("string")
            } else if line.starts_with('-') {
                Some("operator")
            } else {
                None
            };
            if let Some(k) = kind {
                push_span(&mut spans, &mut idx, code, offset, offset + len, k)?;
            }
        }
        offset += len + 1;
    }
    Ok(spans)
}

fn lex_markdown(code: &str) -> Result<Vec<SyntaxHighlightSpan>, String> {
    let mut spans = Vec::new();
    let mut idx = Utf16Index::new();
    let mut offset = 0usize;
    let mut in_fence = false;
    for line in code.split('\n') {
        let len = line.len();
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
            push_span(
                &mut spans,
                &mut idx,
                code,
                offset,
                offset + len,
                "attribute",
            )?;
        } else if in_fence {
            push_span(&mut spans, &mut idx, code, offset, offset + len, "string")?;
        } else if trimmed.starts_with('#') {
            push_span(&mut spans, &mut idx, code, offset, offset + len, "keyword")?;
        } else if trimmed.starts_with('>') {
            push_span(&mut spans, &mut idx, code, offset, offset + len, "comment")?;
        } else {
            // Inline code spans `...` and links [text](url).
            // Cache the next `](` and `)` positions per line so unmatched `[`
            // characters never trigger quadratic suffix rescans.
            let bytes = line.as_bytes();
            let mut next_link_delim = line.find("](");
            let mut i = 0;
            while i < len {
                if bytes[i] == b'`' {
                    let start = i;
                    i += 1;
                    while i < len && bytes[i] != b'`' {
                        i += 1;
                    }
                    if i < len {
                        i += 1;
                    }
                    push_span(
                        &mut spans,
                        &mut idx,
                        code,
                        offset + start,
                        offset + i,
                        "string",
                    )?;
                } else if bytes[i] == b'[' {
                    if let Some(delim) = next_link_delim {
                        let delim = if delim <= i {
                            let next = line[i + 1..].find("](").map(|rel| i + 1 + rel);
                            next_link_delim = next;
                            next
                        } else {
                            Some(delim)
                        };
                        if let Some(close_br) = delim {
                            let url_start = close_br + 2;
                            if let Some(close_paren) = line[url_start..].find(')') {
                                let end = url_start + close_paren + 1;
                                push_span(
                                    &mut spans,
                                    &mut idx,
                                    code,
                                    offset + i,
                                    offset + end,
                                    "function",
                                )?;
                                i = end;
                                continue;
                            }
                            // No closing `)` after `](` anywhere on the rest of the line.
                            next_link_delim = None;
                        }
                    }
                    i += 1;
                } else {
                    i += 1;
                }
            }
        }
        offset += len + 1;
    }
    Ok(spans)
}

fn lex_document(spec: LangSpec, code: &str) -> Result<Vec<SyntaxHighlightSpan>, String> {
    if spec.family == LangFamily::Diff {
        return lex_diff(code);
    }
    if spec.family == LangFamily::Markdown {
        return lex_markdown(code);
    }

    let mut spans = Vec::new();
    let mut idx = Utf16Index::new();
    let bytes = code.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut line_start = true;

    while i < len {
        let b = bytes[i];
        if b == b'\n' {
            line_start = true;
            i += 1;
            continue;
        }
        if b == b' ' || b == b'\t' || b == b'\r' {
            i += 1;
            continue;
        }

        // Line comments
        if let Some(prefix) = spec.line_comment {
            if code[i..].starts_with(prefix) {
                let start = i;
                let end = code[i..].find('\n').map(|n| i + n).unwrap_or(len);
                push_span(&mut spans, &mut idx, code, start, end, "comment")?;
                i = end;
                line_start = false;
                continue;
            }
        }
        if let Some(prefix) = spec.alt_line_comment {
            if code[i..].starts_with(prefix) {
                let start = i;
                let end = code[i..].find('\n').map(|n| i + n).unwrap_or(len);
                push_span(&mut spans, &mut idx, code, start, end, "comment")?;
                i = end;
                line_start = false;
                continue;
            }
        }

        // HTML/Svelte comments <!-- ... -->
        if matches!(spec.family, LangFamily::HtmlXml | LangFamily::SvelteVue)
            && code[i..].starts_with("<!--")
        {
            let start = i;
            let end = code[i + 4..]
                .find("-->")
                .map(|n| i + 4 + n + 3)
                .unwrap_or(len);
            push_span(&mut spans, &mut idx, code, start, end, "comment")?;
            i = end;
            line_start = false;
            continue;
        }

        // Block comments
        if let Some((open, close)) = spec.block_comment {
            if code[i..].starts_with(open) {
                let start = i;
                let end = code[i + open.len()..]
                    .find(close)
                    .map(|n| i + open.len() + n + close.len())
                    .unwrap_or(len);
                push_span(&mut spans, &mut idx, code, start, end, "comment")?;
                i = end;
                line_start = false;
                continue;
            }
        }

        // Python triple-quoted strings / docstrings
        if spec.family == LangFamily::Python
            && (code[i..].starts_with("\"\"\"") || code[i..].starts_with("'''"))
        {
            let delim = &code[i..i + 3];
            let start = i;
            let end = code[i + 3..]
                .find(delim)
                .map(|n| i + 3 + n + 3)
                .unwrap_or(len);
            push_span(&mut spans, &mut idx, code, start, end, "string")?;
            i = end;
            line_start = false;
            continue;
        }

        // Preprocessor directives (#include, #define, #if, ...)
        if spec.supports_hash_directive && line_start && b == b'#' {
            let start = i;
            i += 1;
            while i < len && (bytes[i] == b' ' || bytes[i] == b'\t') {
                i += 1;
            }
            while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            push_span(&mut spans, &mut idx, code, start, i, "attribute")?;
            line_start = false;
            continue;
        }

        // TOML/INI section header [section]
        if spec.family == LangFamily::TomlIni && line_start && b == b'[' {
            let start = i;
            if let Some(close) = code[i..].find('\n') {
                let line_slice = &code[i..i + close];
                if let Some(br) = line_slice.rfind(']') {
                    let end = i + br + 1;
                    push_span(&mut spans, &mut idx, code, start, end, "type")?;
                    i = end;
                    line_start = false;
                    continue;
                }
            } else if let Some(br) = code[i..].rfind(']') {
                let end = i + br + 1;
                push_span(&mut spans, &mut idx, code, start, end, "type")?;
                i = end;
                line_start = false;
                continue;
            }
        }

        // LaTeX commands \section, \textbf
        if spec.family == LangFamily::LaTeX && b == b'\\' {
            let start = i;
            i += 1;
            while i < len && bytes[i].is_ascii_alphabetic() {
                i += 1;
            }
            if i == start + 1 && i < len {
                i += 1;
            }
            push_span(&mut spans, &mut idx, code, start, i, "keyword")?;
            line_start = false;
            continue;
        }

        // Rust attributes #[...]
        if spec.family == LangFamily::Rust
            && b == b'#'
            && i + 1 < len
            && (bytes[i + 1] == b'[' || bytes[i + 1] == b'!')
        {
            let start = i;
            i += 1;
            if i < len && bytes[i] == b'!' {
                i += 1;
            }
            if i < len && bytes[i] == b'[' {
                let mut depth = 1usize;
                i += 1;
                while i < len && depth > 0 {
                    if bytes[i] == b'[' {
                        depth += 1;
                    } else if bytes[i] == b']' {
                        depth -= 1;
                    }
                    i += 1;
                }
            }
            push_span(&mut spans, &mut idx, code, start, i, "attribute")?;
            line_start = false;
            continue;
        }

        // Decorators / annotations / CSS at-rules / Svelte directives (@foo)
        if b == b'@' && i + 1 < len && (bytes[i + 1].is_ascii_alphabetic() || bytes[i + 1] == b'_')
        {
            let start = i;
            i += 1;
            while i < len
                && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'-')
            {
                i += 1;
            }
            push_span(&mut spans, &mut idx, code, start, i, "attribute")?;
            line_start = false;
            continue;
        }

        // HTML / XML / Svelte / Vue tags (<div, </div, <Component)
        if matches!(spec.family, LangFamily::HtmlXml | LangFamily::SvelteVue)
            && b == b'<'
            && i + 1 < len
            && (bytes[i + 1].is_ascii_alphabetic() || bytes[i + 1] == b'/' || bytes[i + 1] == b'!')
        {
            let start = i;
            i += 1;
            if i < len && (bytes[i] == b'/' || bytes[i] == b'!') {
                i += 1;
            }
            while i < len
                && (bytes[i].is_ascii_alphanumeric()
                    || matches!(bytes[i], b'_' | b'-' | b':' | b'.'))
            {
                i += 1;
            }
            push_span(&mut spans, &mut idx, code, start, i, "keyword")?;
            line_start = false;
            continue;
        }

        // Strings: "...", '...', or `...`
        if b == b'"' || b == b'\'' || (b == b'`' && spec.supports_backtick_string) {
            // In Rust, `'a` / `'static` is a lifetime unless it's a char literal `'x'` / `'\n'`.
            if spec.family == LangFamily::Rust && b == b'\'' {
                let is_char_lit = (i + 2 < len && bytes[i + 1] != b'\\' && bytes[i + 2] == b'\'')
                    || (i + 3 < len && bytes[i + 1] == b'\\' && bytes[i + 3] == b'\'');
                if !is_char_lit && i + 1 < len && is_ident_start(bytes[i + 1]) {
                    let start = i;
                    i += 1;
                    while i < len && is_ident_continue(bytes[i]) {
                        i += 1;
                    }
                    push_span(&mut spans, &mut idx, code, start, i, "attribute")?;
                    line_start = false;
                    continue;
                }
            }
            let quote = b;
            let start = i;
            i += 1;
            let mut escaped = false;
            while i < len {
                let ch = bytes[i];
                if ch == b'\n' && quote != b'`' {
                    break;
                }
                if ch == b'\\' && !escaped && quote != b'`' {
                    escaped = true;
                    i += 1;
                    continue;
                }
                if ch == quote && !escaped {
                    i += 1;
                    break;
                }
                escaped = false;
                i += 1;
            }
            // JSON property keys: `"key":`
            let mut kind = "string";
            if spec.family == LangFamily::Json && quote == b'"' {
                let mut k = i;
                while k < len && (bytes[k] == b' ' || bytes[k] == b'\t') {
                    k += 1;
                }
                if k < len && bytes[k] == b':' {
                    kind = "attribute";
                }
            }
            push_span(&mut spans, &mut idx, code, start, i, kind)?;
            line_start = false;
            continue;
        }

        // Numbers (hex, bin, oct, decimal, float, exponent)
        if b.is_ascii_digit() || (b == b'.' && i + 1 < len && bytes[i + 1].is_ascii_digit()) {
            let start = i;
            if b == b'0'
                && i + 1 < len
                && matches!(bytes[i + 1], b'x' | b'X' | b'b' | b'B' | b'o' | b'O')
            {
                i += 2;
                while i < len && (bytes[i].is_ascii_hexdigit() || bytes[i] == b'_') {
                    i += 1;
                }
            } else {
                while i < len
                    && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'.')
                {
                    i += 1;
                }
            }
            push_span(&mut spans, &mut idx, code, start, i, "number")?;
            line_start = false;
            continue;
        }

        // Identifiers, keywords, types, YAML/TOML/CSS keys, functions
        if is_ident_start(b) {
            let start = i;
            i += 1;
            while i < len
                && (is_ident_continue(bytes[i])
                    || (matches!(
                        spec.family,
                        LangFamily::Css | LangFamily::Yaml | LangFamily::TomlIni
                    ) && bytes[i] == b'-'))
            {
                i += 1;
            }
            let word = &code[start..i];
            let mut k = i;
            while k < len && (bytes[k] == b' ' || bytes[k] == b'\t') {
                k += 1;
            }
            let next_non_ws = bytes.get(k).copied();

            let kind = if (spec.family == LangFamily::Yaml && next_non_ws == Some(b':'))
                || (spec.family == LangFamily::TomlIni && line_start && next_non_ws == Some(b'='))
                || (spec.family == LangFamily::Css && next_non_ws == Some(b':'))
            {
                Some("attribute")
            } else if (spec.family == LangFamily::SvelteVue && word.starts_with('$'))
                || keyword_matches(spec, word)
            {
                // Dockerfile line-start keywords are a subset of `keyword_matches`.
                Some("keyword")
            } else if type_matches(spec, word) {
                Some("type")
            } else if next_non_ws == Some(b'(')
                || (spec.family == LangFamily::Rust && next_non_ws == Some(b'!'))
            {
                Some("function")
            } else if is_pascal_type(word) {
                Some("type")
            } else if matches!(
                spec.family,
                LangFamily::Shell | LangFamily::Php | LangFamily::Ruby
            ) && word.starts_with('$')
            {
                Some("variable")
            } else {
                None
            };

            if let Some(k_name) = kind {
                push_span(&mut spans, &mut idx, code, start, i, k_name)?;
            }
            line_start = false;
            continue;
        }

        // Punctuation
        if matches!(
            b,
            b'{' | b'}' | b'(' | b')' | b'[' | b']' | b';' | b',' | b'.'
        ) {
            push_span(&mut spans, &mut idx, code, i, i + 1, "punctuation")?;
            i += 1;
            line_start = false;
            continue;
        }

        // Operators
        if matches!(
            b,
            b'+' | b'-'
                | b'*'
                | b'/'
                | b'%'
                | b'='
                | b'<'
                | b'>'
                | b'!'
                | b'&'
                | b'|'
                | b'^'
                | b'~'
                | b'?'
                | b':'
        ) {
            let start = i;
            i += 1;
            while i < len
                && matches!(
                    bytes[i],
                    b'+' | b'-'
                        | b'*'
                        | b'/'
                        | b'%'
                        | b'='
                        | b'<'
                        | b'>'
                        | b'!'
                        | b'&'
                        | b'|'
                        | b'^'
                        | b'~'
                        | b'?'
                        | b':'
                )
            {
                i += 1;
            }
            push_span(&mut spans, &mut idx, code, start, i, "operator")?;
            line_start = false;
            continue;
        }

        // Advance cleanly over any UTF-8 multi-byte character.
        let ch_len = code[i..].chars().next().map(char::len_utf8).unwrap_or(1);
        i += ch_len;
        line_start = false;
    }

    Ok(spans)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_covers_over_100_languages_and_aliases() {
        assert!(
            SUPPORTED_LANGUAGES.len() >= 100,
            "expected 100+ language entries, got {}",
            SUPPORTED_LANGUAGES.len()
        );
        for lang in SUPPORTED_LANGUAGES {
            assert!(
                supports_language(lang),
                "language {lang} in SUPPORTED_LANGUAGES must be supported"
            );
        }
    }

    #[test]
    fn highlights_every_required_daily_driver_language() {
        let samples: &[(&str, &str, &str)] = &[
            (
                "tsx",
                "export const App: React.FC = () => <div>{count}</div>;",
                "keyword",
            ),
            (
                "go",
                "package main\nfunc serve(ctx context.Context) error { return nil }",
                "keyword",
            ),
            (
                "svelte",
                "<script lang=\"ts\">let count = $state(0);</script><div>{count}</div>",
                "keyword",
            ),
            (
                "html",
                "<!-- note --><div class=\"card\">Hello</div>",
                "comment",
            ),
            (
                "css",
                "@media (min-width: 768px) { .card { color: red; } }",
                "attribute",
            ),
            (
                "c",
                "#include <stdio.h>\nint main(void) { return 0; }",
                "attribute",
            ),
            (
                "cpp",
                "template<typename T> std::vector<T> build() { return {}; }",
                "keyword",
            ),
            (
                "java",
                "@Override public final class Service { int count = 42; }",
                "attribute",
            ),
            (
                "kotlin",
                "data class User(val name: String, val age: Int)",
                "keyword",
            ),
            (
                "sql",
                "SELECT id, name FROM users WHERE active = TRUE;",
                "keyword",
            ),
            (
                "yaml",
                "services:\n  api:\n    image: \"waylode:latest\" # prod",
                "attribute",
            ),
            (
                "toml",
                "[package]\nname = \"waylode\"\nedition = \"2021\"",
                "type",
            ),
            (
                "dockerfile",
                "FROM rust:1.85-slim AS builder\nWORKDIR /app\nRUN cargo build",
                "keyword",
            ),
            (
                "markdown",
                "# Release Notes\nUse `waylode diff` or [docs](https://example.com).",
                "keyword",
            ),
            (
                "protobuf",
                "syntax = \"proto3\";\nmessage ReviewComment { string path = 1; int32 line = 2; }",
                "keyword",
            ),
        ];

        for (lang, code, expected_kind) in samples {
            let spans = highlight_with_lexer(lang, code)
                .unwrap_or_else(|e| panic!("tier-2 lexer failed for {lang}: {e}"))
                .unwrap_or_else(|| panic!("tier-2 lexer did not recognize {lang}"));
            assert!(!spans.is_empty(), "expected non-empty spans for {lang}");
            assert!(
                spans.iter().any(|s| s.kind == *expected_kind),
                "expected kind {expected_kind} for {lang}, got {spans:?}"
            );
            let utf16_len = code.encode_utf16().count() as u32;
            for span in &spans {
                assert!(
                    span.start < span.end && span.end <= utf16_len,
                    "{lang}: bad span {span:?} vs {utf16_len}"
                );
            }
        }
    }

    #[test]
    fn highlights_perl_variables_and_vb_comments_and_bounds_spans() {
        let perl = highlight_with_lexer("perl", "my $count = 42;\nprint $count;\n")
            .expect("perl ok")
            .expect("perl recognized");
        assert!(perl.iter().any(|s| s.kind == "keyword"));
        assert!(perl.iter().any(|s| s.kind == "variable"));

        let vb = highlight_with_lexer("vb", "' VB comment\nDim x As Integer = 1\n")
            .expect("vb ok")
            .expect("vb recognized");
        assert_eq!(vb[0].kind, "comment");
        assert!(vb.iter().any(|s| s.kind == "keyword"));

        // Unmatched `[` characters in Markdown must finish linearly without stalling.
        let brackets = "[".repeat(10_000);
        let md = highlight_with_lexer("markdown", &brackets)
            .expect("markdown ok")
            .expect("markdown recognized");
        assert!(md.is_empty());

        // Exceeding MAX_EMITTED_SPANS must return an explicit error rather than partial spans.
        let dense = ";".repeat(MAX_EMITTED_SPANS + 1);
        assert!(highlight_with_lexer("go", &dense).is_err());
    }

    #[test]
    fn preserves_exact_utf16_offsets_around_surrogate_pairs() {
        let code = "package main // 🚀 café\nfunc run() int { return 7 }";
        let spans = highlight_with_fallback("go", code).expect("go highlight");
        let utf16: Vec<u16> = code.encode_utf16().collect();
        let func_span = spans
            .iter()
            .find(|s| {
                let text = String::from_utf16_lossy(&utf16[s.start as usize..s.end as usize]);
                text == "func"
            })
            .expect("should find func span");
        assert_eq!(func_span.kind, "keyword");
    }

    #[test]
    fn handles_multiline_block_comments_and_refuses_oversized_or_nul() {
        let code = "/* line 1\nstill comment\n*/\nint x = 1;";
        let spans = highlight_with_fallback("c", code).expect("c highlight");
        assert_eq!(spans[0].kind, "comment");
        assert!(spans.iter().any(|s| s.kind == "number"));

        let huge = "a".repeat(MAX_HIGHLIGHT_BYTES + 1);
        assert!(highlight_with_fallback("go", &huge).is_err());
        assert!(highlight_with_fallback("go", "func\0bad").is_err());
        assert!(highlight_with_fallback("unknown_xyz_lang", "hello")
            .expect("unknown ok")
            .is_empty());
    }

    #[test]
    fn resolves_filenames_like_dockerfile_and_makefile() {
        assert!(supports_language("Dockerfile"));
        assert!(supports_language("path/to/Makefile"));
        assert!(supports_language("schema.proto"));
        assert!(supports_language("CMakeLists.txt"));
        assert_eq!(canonical_language("Dockerfile"), Some("dockerfile"));
        assert_eq!(canonical_language("schema.proto"), Some("protobuf"));
        let spans = highlight_with_fallback("Dockerfile", "FROM alpine:3.20\nRUN echo ok").unwrap();
        assert!(spans.iter().any(|s| s.kind == "keyword"));
    }
}
