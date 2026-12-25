// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * The languages `syntaxHighlight.ts` knows from a table rather than by name.
 *
 * The id is what the Rust highlighter is asked for (`src-tauri/src/syntax`),
 * so it is one syntect resolves where syntect has a grammar. Where it has none
 * (Dart, Zig, GraphQL…) the backend answers with no spans and the rules here
 * colour the file instead, which is also what happens while a file is edited.
 */

export interface MultilineRule {
  open: string;
  close: string;
  type: "comment" | "string";
}

export interface LanguageRules {
  lineComments: readonly string[];
  /** Comments and strings that may stay open across a newline. */
  multiline: readonly MultilineRule[];
  /** Characters that open and close a single-line string. */
  quotes: string;
  keywords: ReadonlySet<string>;
  /** Keywords match in any case; the set is lowercase. */
  foldCase?: boolean;
  /** Angle-bracket tags and `<!-- -->` comments. */
  markup?: boolean;
}

export type ExtraLanguage =
  | "java" | "kotlin" | "scala" | "swift" | "csharp" | "fsharp" | "vb" | "php" | "ruby" | "perl"
  | "lua" | "r" | "haskell" | "ocaml" | "clojure" | "lisp" | "erlang" | "elixir" | "groovy" | "dart"
  | "zig" | "nim" | "nix" | "julia" | "powershell" | "bat" | "tcl" | "pascal" | "latex" | "makefile"
  | "cmake" | "hcl" | "protobuf" | "graphql" | "prisma" | "solidity" | "shader" | "asm" | "viml"
  | "objective-c" | "d" | "dot" | "restructuredtext" | "handlebars" | "vue" | "astro" | "ignore";

const comment = (open: string, close: string): MultilineRule => ({ open, close, type: "comment" });
const text = (open: string, close = open): MultilineRule => ({ open, close, type: "string" });

const C_BLOCK = comment("/*", "*/");

function rules(
  lineComments: readonly string[],
  multiline: readonly MultilineRule[],
  quotes: string,
  { keywords }: { keywords: string },
  extra: Partial<LanguageRules> = {},
): LanguageRules {
  return { lineComments, multiline, quotes, keywords: new Set(keywords.split(" ").filter(Boolean)), ...extra };
}

const JS_WORDS =
  "async await break case catch class const continue default delete do else export extends false finally for from function if import in instanceof let new null of return static super switch this throw true try typeof undefined var void while yield type interface enum as";

export const EXTRA_LANGUAGES: Readonly<Record<ExtraLanguage, LanguageRules>> = {
  java: rules(["//"], [C_BLOCK, text('"""')], "\"'", {
    keywords: "abstract assert boolean break byte case catch char class const continue default do double else enum extends final finally float for if implements import instanceof int interface long native new null package permits private protected public record return sealed short static super switch synchronized this throw throws transient true false try var void volatile while yield",
  }),
  kotlin: rules(["//"], [C_BLOCK, text('"""')], "\"'", {
    keywords: "abstract actual annotation as break by catch class companion const constructor continue crossinline data do else enum expect external false final finally for fun if import in infix init inline inner interface internal is lateinit null object open operator out override package private protected public reified return sealed super suspend tailrec this throw true try typealias val var vararg when where while",
  }),
  scala: rules(["//"], [C_BLOCK, text('"""')], "\"", {
    keywords: "abstract case catch class def do else enum export extends extension false final finally for forSome given if implicit import inline lazy match new null object override package private protected return sealed super then this throw trait true try type using val var while with yield",
  }),
  swift: rules(["//"], [C_BLOCK, text('"""')], "\"", {
    keywords: "actor any as associatedtype async await break case catch class continue convenience default defer deinit didSet do dynamic else enum extension fallthrough false fileprivate final for func get guard if import in indirect init inout internal is lazy let mutating nil nonisolated open operator optional override private protocol public repeat required rethrows return self Self set some static struct subscript super switch throw throws true try typealias unowned var weak where while willSet",
  }),
  csharp: rules(["//"], [C_BLOCK, text('"""')], "\"'", {
    keywords: "abstract as async await base bool break byte case catch char checked class const continue decimal default delegate do double else enum event explicit extern false finally fixed float for foreach get goto if implicit in init int interface internal is lock long namespace new null object operator out override params partial private protected public readonly record ref required return sbyte sealed set short sizeof stackalloc static string struct switch this throw true try typeof uint ulong unchecked unsafe ushort using var virtual void volatile when where while with yield",
  }),
  fsharp: rules(["//"], [comment("(*", "*)"), text('"""')], "\"", {
    keywords: "abstract and as assert async base begin class default delegate do done downcast downto elif else end exception extern false finally fixed for fun function global if in inherit inline interface internal lazy let match member module mutable namespace new not null of open or override private public rec return static struct then to true try type upcast use val void when while with yield",
  }),
  vb: rules(["'"], [], "\"", {
    keywords: "and andalso as boolean byref byval call case catch class const dim do each else elseif end enum event exit false finally for friend function get handles if implements imports in inherits integer interface is isnot let loop me module mustinherit namespace new next not nothing of on option optional or orelse overridable overrides private property protected public raiseevent readonly return select set shared step string structure sub then throw to true try using when while with",
  }, { foldCase: true }),
  php: rules(["//", "#"], [C_BLOCK], "\"'`", {
    keywords: "abstract and array as break callable case catch class clone const continue declare default do echo else elseif empty enum extends false final finally fn for foreach function global goto if implements include include_once instanceof insteadof interface isset list match namespace new null or print private protected public readonly require require_once return static switch throw trait true try unset use var while xor yield",
  }, { markup: true }),
  ruby: rules(["#"], [comment("=begin", "=end")], "\"'`", {
    keywords: "alias and begin break case class def defined? do else elsif end ensure extend false for if in include module next nil not or private protected public raise redo require require_relative rescue retry return self super then true undef unless until when while yield attr_accessor attr_reader attr_writer",
  }),
  perl: rules(["#"], [comment("=pod", "=cut")], "\"'`", {
    keywords: "and bless chomp cmp continue die do each else elsif eq eval for foreach given if keys last lc local my ne next no not or our package print push redo ref require return shift sub undef unless until use values wantarray when while",
  }),
  lua: rules(["--"], [comment("--[[", "]]"), text("[[", "]]")], "\"'", {
    keywords: "and break do else elseif end false for function goto if in local nil not or repeat return then true until while",
  }),
  r: rules(["#"], [], "\"'`", {
    keywords: "break else FALSE for function if in Inf NA NaN next NULL repeat return TRUE while library require",
  }),
  haskell: rules(["--"], [comment("{-", "-}")], "\"", {
    keywords: "case class data default deriving do else forall foreign if import in infix infixl infixr instance let module newtype of qualified then type where",
  }),
  ocaml: rules([], [comment("(*", "*)")], "\"", {
    keywords: "and as assert begin class constraint do done downto else end exception external false for fun function functor if in include inherit initializer lazy let match method module mutable new object of open private rec sig struct then to true try type val virtual when while with",
  }),
  clojure: rules([";"], [], "\"", {
    keywords: "def defn defn- defmacro defmethod defmulti defprotocol defrecord deftype do doseq fn for if if-let let letfn loop nil ns or quote recur require true false when when-let while",
  }),
  lisp: rules([";"], [comment("#|", "|#")], "\"", {
    keywords: "and car cdr cond cons defconst defmacro defparameter defun defvar do dolist dotimes if lambda let let* loop nil or progn quote require setf setq t unless when while define begin",
  }),
  erlang: rules(["%"], [], "\"'", {
    keywords: "after and andalso band begin bnot bor bsl bsr bxor case catch cond div end fun if let maybe not of or orelse receive rem try when xor",
  }),
  elixir: rules(["#"], [text('"""'), text("'''")], "\"'", {
    keywords: "after alias and case catch cond def defexception defguard defimpl defmacro defmacrop defmodule defp defprotocol defstruct do else end false fn for if import in nil not or quote raise receive require rescue super true try unless unquote use when with",
  }),
  groovy: rules(["//"], [C_BLOCK, text('"""'), text("'''")], "\"'", {
    keywords: "abstract as assert boolean break case catch class const continue def default do else enum extends false final finally for if implements import in instanceof int interface new null package pipeline private protected public return stage stages static steps super switch this throw throws trait true try void while",
  }),
  dart: rules(["//"], [C_BLOCK, text('"""'), text("'''")], "\"'", {
    keywords: "abstract as assert async await base break case catch class const continue covariant default deferred do dynamic else enum export extends extension external factory false final finally for Function get if implements import in interface is late library mixin new null on operator part required rethrow return sealed set show static super switch sync this throw true try typedef var void when while with yield",
  }),
  zig: rules(["//"], [], "\"'", {
    keywords: "align allowzero and anyframe anytype asm async await break callconv catch comptime const continue defer else enum errdefer error export extern false fn for if inline noalias null or orelse packed pub resume return struct suspend switch test threadlocal true try undefined union unreachable usingnamespace var volatile while",
  }),
  nim: rules(["#"], [comment("#[", "]#"), text('"""')], "\"'", {
    keywords: "addr and as asm bind block break case cast concept const continue converter defer discard distinct div do elif else end enum except export false finally for from func if import in include interface is isnot iterator let macro method mixin mod nil not notin object of or out proc ptr raise ref return shl shr static template true try tuple type using var when while xor yield",
  }),
  nix: rules(["#"], [C_BLOCK, text("''")], "\"", { keywords: "assert else false if import in inherit let null or rec then true with" }),
  julia: rules(["#"], [comment("#=", "=#"), text('"""')], "\"", {
    keywords: "abstract baremodule begin break catch const continue do else elseif end export false finally for function global if import in isa let local macro missing module mutable nothing primitive quote return struct true try type using where while",
  }),
  powershell: rules(["#"], [comment("<#", "#>"), text('@"', '"@'), text("@'", "'@")], "\"'", {
    keywords: "begin break catch class continue data do dynamicparam else elseif end enum exit filter finally for foreach from function hidden if in param process return static switch throw trap try until using while",
  }, { foldCase: true }),
  bat: rules(["::", "REM ", "rem ", "Rem "], [], "\"", {
    keywords: "call cd choice cls copy defined del do echo else endlocal equ errorlevel exist exit for geq goto gtr if in leq lss md mkdir move neq not off on pause popd pushd rd ren rmdir set setlocal shift start title type",
  }, { foldCase: true }),
  tcl: rules(["#"], [], "\"", {
    keywords: "after append array break catch continue dict else elseif error eval exit expr for foreach global if incr info lappend lindex list llength namespace package proc puts return set source string switch then unset upvar uplevel variable while",
  }),
  pascal: rules(["//"], [comment("{", "}"), comment("(*", "*)")], "'", {
    keywords: "and array as asm begin case class const constructor destructor div do downto else end except exports file finalization finally for function goto if implementation in inherited initialization inline interface is label library mod nil not object of on operator or out packed private procedure program property protected public published raise record repeat resourcestring set shl shr string then threadvar to try type unit until uses var while with xor",
  }, { foldCase: true }),
  latex: rules(["%"], [comment("\\begin{comment}", "\\end{comment}")], "", { keywords: "" }),
  makefile: rules(["#"], [], "\"'", {
    keywords: "define else endef endif export ifdef ifeq ifndef ifneq include override private undefine unexport vpath",
  }),
  cmake: rules(["#"], [comment("#[[", "]]")], "\"", {
    keywords: "add_compile_options add_custom_command add_custom_target add_executable add_library add_subdirectory add_test and cmake_minimum_required cmake_policy defined else elseif endforeach endfunction endif endmacro endwhile exists file find_library find_package find_path find_program foreach function get_filename_component if include include_directories install link_libraries list macro matches message not off on option or project return set set_property set_target_properties string strequal target_compile_definitions target_compile_options target_include_directories target_link_libraries target_sources unset version_greater version_less while",
  }, { foldCase: true }),
  hcl: rules(["#", "//"], [C_BLOCK], "\"", {
    keywords: "data dynamic each else endfor endif false for for_each if in lifecycle locals module moved null output provider provisioner required_providers resource source terraform true variable",
  }),
  protobuf: rules(["//"], [C_BLOCK], "\"'", {
    keywords: "bool bytes double edition enum extend extensions false fixed32 fixed64 float import int32 int64 map message oneof option optional package public repeated required reserved returns rpc service sfixed32 sfixed64 sint32 sint64 stream string syntax to true uint32 uint64 weak",
  }),
  graphql: rules(["#"], [text('"""')], "\"", {
    keywords: "directive enum extend false fragment implements input interface mutation null on query repeatable scalar schema subscription true type union",
  }),
  prisma: rules(["//"], [C_BLOCK], "\"", { keywords: "datasource enum false generator model null true type view" }),
  solidity: rules(["//"], [C_BLOCK], "\"'", {
    keywords: "abstract address anonymous as assembly bool break bytes calldata catch constant constructor continue contract delete do else emit enum error event external fallback false final fixed for from function if immutable import indexed interface internal is library mapping memory modifier new override payable pragma private public pure receive return returns revert storage string struct super this throw true try type unchecked uint uint256 unicode using view virtual while",
  }),
  shader: rules(["//"], [C_BLOCK], "\"", {
    keywords: "attribute break buffer case cbuffer const continue default discard do else enable false flat float float2 float3 float4 float4x4 fn for half if in inout int invariant layout let loop lowp highp mat2 mat3 mat4 mediump out override precision return sampler sampler2D samplerCube shared smooth struct switch texture true uniform var varying vec2 vec3 vec4 void while",
  }),
  asm: rules([";", "//"], [C_BLOCK], "\"'", {
    keywords: "add and bss byte call cmp data db dd dec div dq dw equ extern global globl inc int jae jb je jg jge jl jle jmp jne jnz jz lea leave loop mov movzx mul neg nop not or pop push ret rodata section segment shl shr sub syscall test text xor",
  }, { foldCase: true }),
  viml: rules([], [], "'", {
    keywords: "augroup autocmd call catch colorscheme command echo else elseif endfor endfunction endif endtry endwhile execute filetype finally for function highlight if inoremap let map nmap nnoremap noremap return runtime set setlocal silent source syntax try unlet vnoremap while",
  }),
  "objective-c": rules(["//"], [C_BLOCK], "\"'", {
    keywords: "BOOL break case char const continue default do double else enum extern float for goto id if import include inline instancetype int interface long nil nonatomic NO nullable property protocol readonly register return self short signed sizeof static strong struct super switch typedef union unsigned void volatile weak while YES",
  }),
  d: rules(["//"], [C_BLOCK, comment("/+", "+/"), text("`")], "\"'", {
    keywords: "abstract alias align asm assert auto body bool break byte case cast catch char class const continue dchar debug default delegate delete deprecated do double else enum export extern false final finally float for foreach foreach_reverse function goto if immutable import in inout int interface invariant is lazy long mixin module new nothrow null out override package pragma private protected public pure real ref return scope shared short static struct super switch synchronized template this throw true try typeid typeof ubyte uint ulong union unittest ushort version void wchar while with",
  }),
  dot: rules(["//", "#"], [C_BLOCK], "\"", { keywords: "digraph edge graph node strict subgraph" }),
  restructuredtext: rules([".. "], [], "`", { keywords: "" }),
  handlebars: rules([], [comment("{{!--", "--}}")], "\"'", { keywords: "each else if include let unless with" }, { markup: true }),
  vue: rules(["//"], [C_BLOCK, text("`")], "\"'", { keywords: JS_WORDS }, { markup: true }),
  astro: rules(["//"], [C_BLOCK, text("`")], "\"'", { keywords: JS_WORDS }, { markup: true }),
  ignore: rules(["#"], [], "", { keywords: "" }),
};

/** What a file is, by extension. Ids outside `EXTRA_LANGUAGES` are the tokenizer's own. */
type KnownLanguage =
  | "typescript" | "javascript" | "html" | "css" | "json" | "yaml" | "markdown" | "python" | "go"
  | "shell" | "cpp" | "sql" | "toml" | "xml";

const table = (rows: Partial<Record<ExtraLanguage | KnownLanguage, string>>) => {
  const map = new Map<string, ExtraLanguage | KnownLanguage>();
  for (const [language, names] of Object.entries(rows)) {
    for (const name of names.split(" ")) map.set(name, language as ExtraLanguage | KnownLanguage);
  }
  return map;
};

const BY_EXTENSION = table({
  javascript: "es6 jsm",
  html: "xhtml shtml ejs njk",
  css: "pcss postcss styl",
  json: "jsonl ndjson geojson webmanifest map har ipynb topojson code-workspace",
  yaml: "eyaml sublime-syntax cff",
  markdown: "mkd mkdn mdown qmd rmd",
  python: "pyi pyx pxd bzl bazel star gyp gypi",
  shell: "ksh command bats ebuild",
  cpp: "hh c++ h++ inl ipp tpp ino cu cuh cppm ixx",
  sql: "psql pgsql mysql ddl dml",
  toml: "cfg cnf properties service desktop editorconfig gitconfig gitmodules inf reg timer socket",
  xml: "xsd xsl xslt plist csproj fsproj vbproj vcxproj props targets xaml rss atom kml gpx resx storyboard xib wsdl dtd iml nuspec axml tmlanguage",
  java: "java jsh",
  kotlin: "kt kts",
  scala: "scala sc sbt",
  swift: "swift",
  csharp: "cs csx",
  fsharp: "fs fsi fsx",
  vb: "vb vbs bas",
  php: "php phtml php3 php4 php5 php7 php8",
  ruby: "rb rake gemspec podspec ru erb jbuilder",
  perl: "pl pm t pod",
  lua: "lua luau rockspec",
  r: "r rprofile",
  haskell: "hs lhs cabal",
  ocaml: "ml mli mll mly",
  clojure: "clj cljs cljc edn",
  lisp: "lisp lsp el scm ss rkt",
  erlang: "erl hrl",
  elixir: "ex exs heex eex",
  groovy: "groovy gradle gvy jenkinsfile",
  dart: "dart",
  zig: "zig zon",
  nim: "nim nims nimble",
  nix: "nix",
  julia: "jl",
  powershell: "ps1 psm1 psd1",
  bat: "bat cmd",
  tcl: "tcl tk",
  pascal: "pas dpr lpr",
  latex: "tex sty cls ltx bib",
  makefile: "mk mak",
  cmake: "cmake",
  hcl: "hcl tf tfvars nomad",
  protobuf: "proto",
  graphql: "graphql gql graphqls",
  prisma: "prisma",
  solidity: "sol",
  shader: "glsl vert frag geom comp tesc tese wgsl hlsl fx metal",
  asm: "asm s nasm",
  viml: "vim vimrc",
  "objective-c": "m mm",
  d: "d di",
  dot: "dot gv",
  restructuredtext: "rst rest",
  handlebars: "hbs handlebars mustache",
  vue: "vue",
  astro: "astro",
  ignore: "gitignore dockerignore npmignore eslintignore prettierignore ignore gitattributes",
});

const BY_FILENAME = table({
  json: ".prettierrc .eslintrc .babelrc .swcrc .stylelintrc .jshintrc composer.lock pipfile.lock flake.lock deno.lock bun.lock",
  yaml: ".clang-format .clang-tidy yarn.lock .clangd",
  toml: "cargo.lock poetry.lock uv.lock pdm.lock pipfile .npmrc .yarnrc .flake8 .pylintrc .gitmodules",
  python: "sconstruct sconscript tiltfile",
  go: "go.mod go.work",
  shell: ".bashrc .bash_profile .bash_aliases .bash_logout .profile .zshrc .zshenv .zprofile .zlogin .kshrc .envrc pkgbuild apkbuild containerfile procfile",
  ruby: "gemfile rakefile podfile brewfile vagrantfile fastfile appfile dangerfile guardfile capfile",
  groovy: "jenkinsfile",
  cmake: "cmakelists.txt",
  viml: ".vimrc .gvimrc _vimrc",
  makefile: "gnumakefile.am kbuild",
  ignore: "codeowners .gitkeep",
});

/** The language of a path the tokenizer's own list did not recognise, or null. */
export function extraLanguageFromPath(filePath: string): ExtraLanguage | KnownLanguage | null {
  const base = filePath.slice(Math.max(filePath.lastIndexOf("/"), filePath.lastIndexOf("\\")) + 1).toLowerCase();
  const named = BY_FILENAME.get(base);
  if (named) return named;
  // Bazel's two, by exact case: a script called `build` is not one of them.
  if (/(?:^|[\\/])(?:BUILD|WORKSPACE)$/.test(filePath)) return "python";
  // `Dockerfile.dev`, `.env.local`: the kind is in front of the dot.
  if (/^(?:docker|container)file\./.test(base) || base.startsWith("makefile.")) return "shell";
  if (base.startsWith(".env.")) return "toml";
  const dot = base.lastIndexOf(".");
  return dot === -1 ? null : (BY_EXTENSION.get(base.slice(dot + 1)) ?? null);
}
