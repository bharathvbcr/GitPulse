//! A file-scoped index update against a cold index of the same tree.
//!
//! Every edit either answers as a cold index does, table for table, or is
//! refused. Which of the two is stated for each, so an edit that needs no full
//! index is not quietly given one.

use super::*;
use devmap_extract::extract_file;
use snapshot::DeltaIndexOutcome;

type Files<'a> = [(&'a str, &'a str)];

struct Edit {
    what: &'static str,
    path: &'static str,
    text: &'static str,
    by_delta: bool,
}

const fn full(what: &'static str, path: &'static str, text: &'static str) -> Edit {
    Edit {
        what,
        path,
        text,
        by_delta: false,
    }
}

const fn delta(what: &'static str, path: &'static str, text: &'static str) -> Edit {
    Edit {
        what,
        path,
        text,
        by_delta: true,
    }
}

fn indexed(corpus: &[Extraction], manifests: &ProjectManifests) -> Resolver {
    let mut resolver = Resolver::new();
    resolver.index_project_manifests(manifests);
    resolver.index_extractions(corpus);
    resolver
}

fn resolved(resolver: &Resolver, corpus: &[Extraction]) -> (String, String) {
    let result = resolver
        .resolve_all_with_limits(corpus, crate::ResolutionLimits::default())
        .unwrap();
    (
        serde_json::to_string_pretty(&result.edges).unwrap(),
        serde_json::to_string_pretty(&result.unresolved).unwrap(),
    )
}

/// Apply `edits` in turn to `files`, by delta wherever one is accepted.
fn edits_equal_a_cold_index(files: &Files, edits: &[Edit]) {
    edits_equal_a_cold_index_of(&ProjectManifests::default(), files, edits);
}

fn edits_equal_a_cold_index_of(manifests: &ProjectManifests, files: &Files, edits: &[Edit]) {
    let mut corpus: Vec<Extraction> = files
        .iter()
        .map(|(path, text)| extract_file(path, text))
        .collect();
    corpus.sort_by(|a, b| a.file_path.cmp(&b.file_path));
    let mut warm = indexed(&corpus, manifests);
    for edit in edits {
        let what = edit.what;
        let next = extract_file(edit.path, edit.text);
        let held = corpus
            .iter_mut()
            .find(|ext| ext.file_path == edit.path)
            .unwrap();
        let prior = std::mem::replace(held, next.clone());
        let outcome = warm.update_extractions_delta(&[next], &[prior], &[]);
        assert_eq!(
            matches!(outcome, DeltaIndexOutcome::Applied { .. }),
            edit.by_delta,
            "{what}: {outcome:?}"
        );
        let cold = indexed(&corpus, manifests);
        if !edit.by_delta {
            warm = cold;
            continue;
        }
        assert_eq!(
            warm.bucket_fingerprints_sorted(),
            cold.bucket_fingerprints_sorted(),
            "{what}: index tables"
        );
        assert!(
            warm.imported_names.is_superset(&cold.imported_names),
            "{what}: what the edited file imports was not recorded"
        );
        assert_eq!(
            resolved(&warm, &corpus),
            resolved(&cold, &corpus),
            "{what}: graph"
        );
    }
}

#[test]
fn a_python_package_that_republishes_names() {
    edits_equal_a_cold_index(
        &[
            ("p/a.py", "class A:\n    def run(self):\n        return 1\n\n\ndef helper():\n    return 2\n"),
            ("p/__init__.py", "from .a import A\n"),
            ("p/late.py", "LATE = 1\n"),
            ("app.py", "from p import A, helper, late\n\n\ndef f():\n    A().run()\n    helper()\n    late()\n"),
            ("star.py", "from p.a import *\n\n\ndef g():\n    helper()\n    added()\n"),
            ("lone.py", "def lone():\n    return 1\n"),
            ("c.py", "import os\n\n\ndef c():\n    return os.getcwd()\n"),
        ],
        &[
            full("lift one more", "p/__init__.py", "from .a import A, helper\n"),
            full("lift it renamed", "p/__init__.py", "from .a import A as B, helper\n"),
            full("a name of its submodule", "p/__init__.py", "from .a import A, helper\n\n\ndef late():\n    return 1\n"),
            full("lift nothing", "p/__init__.py", "X = 1\n"),
            delta("the body of a starred module", "p/a.py", "class A:\n    def run(self):\n        return 9\n\n\ndef helper():\n    return 3\n"),
            full("a name a star brings in", "p/a.py", "class A:\n    def run(self):\n        return 9\n\n\ndef helper():\n    return 3\n\n\ndef added():\n    return 1\n"),
            full("a function made a method", "p/a.py", "class A:\n    def run(self):\n        return 9\n\n    def helper(self):\n        return 3\n\n\ndef added():\n    return 1\n"),
            delta("a function no file imports", "lone.py", "def lone():\n    return two()\n\n\ndef two():\n    return 2\n"),
            delta("an import from inside the tree", "c.py", "from lone import two\n\n\ndef c():\n    return two()\n"),
            full("which is now asked for", "lone.py", "def lone():\n    return 1\n"),
            delta("an import nothing lifts, dropped", "c.py", "def c():\n    return 1\n"),
        ],
    );
}

#[test]
fn a_python_class_written_through_its_module() {
    let one = "class K:\n    def one(self):\n        return 1\n";
    edits_equal_a_cold_index(
        &[
            ("x.py", one),
            ("y.py", one),
            ("q/__init__.py", ""),
            ("q/m.py", "X = 1\n"),
            ("r.py", "X = 1\n"),
            (
                "use.py",
                "import r\nfrom q import m\n\n\ndef f(a: m.K, b: r.K):\n    a.go()\n    b.go()\n",
            ),
        ],
        &[
            full(
                "a third class, behind `from q import m`",
                "q/m.py",
                "class K:\n    def go(self):\n        return 1\n",
            ),
            full(
                "a fourth, behind `import r`",
                "r.py",
                "class K:\n    def go(self):\n        return 1\n",
            ),
            delta(
                "a function beside it",
                "r.py",
                "class K:\n    def go(self):\n        return 1\n\n\ndef more():\n    return 1\n",
            ),
        ],
    );
}

#[test]
fn a_type_name_that_stops_being_unique() {
    let engine = "class Engine:\n    def go(self):\n        return 1\n";
    let other = "class Engine:\n    def stop(self):\n        return 1\n";
    edits_equal_a_cold_index(
        &[
            ("a.py", engine),
            ("other.py", "X = 1\n"),
            ("third.py", "X = 1\n"),
            ("use.py", "def f():\n    y = Engine()\n    y.go()\n"),
        ],
        &[
            full("a second", "other.py", other),
            delta("a third", "third.py", other),
            delta("two again", "other.py", "X = 2\n"),
            full("one again", "third.py", "X = 2\n"),
        ],
    );
    edits_equal_a_cold_index(
        &[
            ("a.ts", "export class Engine { go() { return 1; } }\n"),
            ("other.ts", "export const x = 1;\n"),
            (
                "use.ts",
                "export function f() { const y = new Engine(); y.go(); }\n",
            ),
        ],
        &[
            full(
                "a second",
                "other.ts",
                "class Engine { stop() { return 1; } }\nexport const x = 1;\n",
            ),
            full("one again", "other.ts", "export const x = 1;\n"),
        ],
    );
}

#[test]
fn a_rust_item_a_child_module_globs_or_names() {
    edits_equal_a_cold_index(
        &[
            ("src/lib.rs", "pub mod m;\npub mod n;\n"),
            ("src/m.rs", "pub fn b() {}\nmod t;\n"),
            ("src/m/t.rs", "use super::*;\npub fn go() { a(); }\n"),
            ("src/n.rs", "fn p() {}\nmod u;\npub fn q() { p(); }\n"),
            (
                "src/n/u.rs",
                "use super::p;\nuse crate::m::Kind;\npub fn go() { p(); }\n",
            ),
        ],
        &[
            full(
                "private item under a glob",
                "src/m.rs",
                "pub fn b() {}\nfn a() {}\nmod t;\n",
            ),
            full(
                "its visibility",
                "src/m.rs",
                "pub fn b() {}\npub fn a() {}\nmod t;\n",
            ),
            delta(
                "its body",
                "src/m.rs",
                "pub fn b() { a(); }\npub fn a() {}\nmod t;\n",
            ),
            full("and away again", "src/m.rs", "pub fn b() {}\nmod t;\n"),
            delta(
                "private item no import names",
                "src/n.rs",
                "fn p() {}\nfn r() {}\nmod u;\npub fn q() { p(); r(); }\n",
            ),
            full(
                "private item an import names",
                "src/n.rs",
                "fn r() {}\nmod u;\npub fn q() { r(); }\n",
            ),
        ],
    );
}

#[test]
fn a_typescript_name_another_file_imports() {
    edits_equal_a_cold_index(
        &[
            ("m.ts", "export function b() { return 1; }\n"),
            ("user.ts", "import { a } from './m';\nexport function go() { return a.x(); }\n"),
            ("hop.ts", "export { late } from './deep';\n"),
            ("deep.ts", "const other = 1;\nexport function early() { return other; }\n"),
            ("end.ts", "import { late } from './hop';\nexport function run() { return late(); }\n"),
        ],
        &[
            delta("a constant nobody imports", "m.ts", "export function b() { return c; }\nconst c = 1;\n"),
            full("an unexported object they do", "m.ts", "export function b() { return 1; }\nconst a = { x() { return 1; } };\n"),
            full("what a re-export ends at", "deep.ts", "const other = 1;\nexport function early() { return other; }\nfunction late() { return 1; }\n"),
        ],
    );
}

/// The members of an object shape are evaluated when it is indexed, through
/// functions, values and imports of other files.
#[test]
fn a_typescript_declaration_an_object_shape_is_built_from() {
    edits_equal_a_cold_index(
        &[
            ("api.ts", "export type Api = { load: () => void };\nexport type Alt = { save: () => void };\n"),
            ("make.ts", "import { Api, Alt } from './api';\nexport function make(): Api { return null as any; }\nexport function idle() { return 1; }\n"),
            ("value.ts", "import { make } from './make';\nexport const held = make();\n"),
            ("shape.ts", "import { held } from './value';\nimport { make } from './make';\nfunction inner() { return 1; }\nexport function build() {\n  const own = make();\n  return { held, own, inner };\n}\n"),
            ("use.ts", "import { build } from './shape';\nexport function go() { const b = build(); b.held.load(); b.own.load(); b.inner(); }\n"),
        ],
        &[
            delta("a function it does not reach", "make.ts", "import { Api, Alt } from './api';\nexport function make(): Api { return null as any; }\nexport function idle() { return other(); }\nfunction other() { return 2; }\n"),
            full("the return type of a function it calls", "make.ts", "import { Api, Alt } from './api';\nexport function make(): Alt { return null as any; }\nexport function idle() { return 1; }\n"),
            full("where that type is imported from", "make.ts", "import { Alt } from './elsewhere';\nexport function make(): Alt { return null as any; }\nexport function idle() { return 1; }\n"),
            full("what a value it forwards is built by", "value.ts", "import { idle } from './make';\nexport const held = idle();\n"),
            full("a declaration of its own file", "shape.ts", "import { held } from './value';\nimport { make } from './make';\nexport function build() {\n  const own = make();\n  return { held, own, inner };\n}\n"),
        ],
    );
}

/// What a function returns matters to no other file's index entries while no
/// file declares an object shape. Where one does, a type it was missing does.
#[test]
fn a_return_type_is_published_to_object_shapes_alone() {
    let models =
        "export class Alpha { run() { return 1; } }\nexport class Beta { run() { return 2; } }\n";
    let make = |class: &str| -> &'static str {
        match class {
            "Alpha" => "import { Alpha, Beta } from './models';\nexport function make(): Alpha { return new Alpha(); }\n",
            _ => "import { Alpha, Beta } from './models';\nexport function make(): Beta { return new Beta(); }\n",
        }
    };
    edits_equal_a_cold_index(
        &[
            ("models.ts", models),
            ("factory.ts", make("Alpha")),
            ("caller.ts", "import { make } from './factory';\nexport function go() { const x = make(); return x.run(); }\n"),
        ],
        &[delta("another return type", "factory.ts", make("Beta"))],
    );
    edits_equal_a_cold_index(
        &[
            ("other.ts", "export const nothing = 1;\n"),
            ("make.ts", "export function make(): Api { return null as any; }\n"),
            ("shape.ts", "import { make } from './make';\nexport function build() {\n  const own = make();\n  return { own };\n}\n"),
            ("use.ts", "import { build } from './shape';\nexport function go() { const b = build(); b.own.load(); }\n"),
        ],
        &[full("the type a shape was missing", "other.ts", "export const nothing = 1;\ninterface Api { load(): void }\n")],
    );
}

/// A script that sources another binds every name the other declares when it is
/// itself indexed, so an edit that adds or drops one is refused while the file
/// is sourced and taken when nothing sources it.
#[test]
fn scripts_and_data_files_are_taken_by_name() {
    edits_equal_a_cold_index(
        &[
            ("lib.sh", "start() { echo hi; }\n"),
            ("run.sh", ". ./lib.sh\nstart\nstop\n"),
            ("alone.sh", "go() { echo go; }\ngo\n"),
            ("Lib.ps1", "function Start-It { Write-Host hi }\n"),
            ("Run.ps1", ". ./Lib.ps1\nStart-It\nStop-It\n"),
            ("README.md", "# Title\n\nSee [guide](docs/guide.md).\n"),
            ("docs/guide.md", "# Guide\n"),
            ("data.json", "{\"alpha\": 1}\n"),
            ("deploy.yaml", "name: demo\n"),
            ("settings.toml", "[demo]\nname = \"demo\"\n"),
            ("schema.sql", "CREATE TABLE a (id INTEGER);\n"),
            ("site.css", ".a { color: red; }\n"),
            (
                "main.tf",
                "variable \"region\" {}\noutput \"o\" { value = var.region }\n",
            ),
            (
                "api.proto",
                "syntax = \"proto3\";\nimport \"base.proto\";\nmessage A { B b = 1; }\n",
            ),
            (
                "base.proto",
                "syntax = \"proto3\";\nmessage B { string id = 1; }\n",
            ),
            (
                "page.ts",
                "import data from './data.json';\nexport function f() { return data.alpha; }\n",
            ),
        ],
        &[
            delta(
                "a comment in a sourced script",
                "lib.sh",
                "# lib\nstart() { echo hi; }\n",
            ),
            full(
                "a sourced script gains a function",
                "lib.sh",
                "start() { echo hi; }\nstop() { echo no; }\n",
            ),
            full(
                "a sourced script loses a function",
                "lib.sh",
                "start() { echo hi; }\n",
            ),
            delta(
                "a script nothing sources",
                "alone.sh",
                "go() { echo go; }\nstop() { go; }\nstop\n",
            ),
            full(
                "a sourced PowerShell script gains a function",
                "Lib.ps1",
                "function Start-It { Write-Host hi }\nfunction Stop-It { Write-Host no }\n",
            ),
            delta(
                "a heading and a link",
                "README.md",
                "# Title\n\nSee [guide](docs/guide.md).\n\n## Added\n\n[data](data.json)\n",
            ),
            delta("a JSON key", "data.json", "{\"alpha\": 1, \"beta\": 2}\n"),
            delta(
                "a YAML key",
                "deploy.yaml",
                "name: demo\njobs:\n  start: 1\n",
            ),
            delta(
                "a TOML table",
                "settings.toml",
                "[demo]\nname = \"demo\"\n\n[tool.other]\nx = 1\n",
            ),
            delta(
                "a SQL column",
                "schema.sql",
                "-- tables\nCREATE TABLE a (id INTEGER, n TEXT);\n",
            ),
            full(
                "a SQL table, the one type of its name",
                "schema.sql",
                "CREATE TABLE a (id INTEGER);\nCREATE TABLE b (id INTEGER REFERENCES a(id));\n",
            ),
            delta(
                "a CSS rule",
                "site.css",
                ".a { color: red; }\n#b { color: blue; }\n",
            ),
            delta(
                "a Terraform variable",
                "main.tf",
                "variable \"region\" {}\nvariable \"zone\" {}\noutput \"o\" { value = var.zone }\n",
            ),
            delta(
                "a protobuf field",
                "base.proto",
                "syntax = \"proto3\";\nmessage B { string id = 1; int32 n = 2; }\n",
            ),
            full(
                "a protobuf message, the one type of its name",
                "base.proto",
                "syntax = \"proto3\";\nmessage B { string id = 1; }\nmessage C { B b = 1; }\n",
            ),
        ],
    );
}

/// `export * from` publishes every name of the file it names and of no other,
/// so a barrel somewhere in the corpus does not decide for the rest.
#[test]
fn a_star_re_export_speaks_for_its_own_target() {
    edits_equal_a_cold_index(
        &[
            ("barrel.ts", "export * from './a';\n"),
            ("a.ts", "export function one() { return 1; }\n"),
            ("b.ts", "export function two() { return 2; }\n"),
            (
                "use.ts",
                "import { one, late } from './barrel';\nimport { two } from './b';\nexport function u() { return one() + two() + late(); }\n",
            ),
        ],
        &[
            delta(
                "a file no barrel names exports another function",
                "b.ts",
                "export function two() { return 2; }\nexport function three() { return 3; }\n",
            ),
            full(
                "an export takes the name of an import",
                "b.ts",
                "import { one } from './a';\nexport function two() { return one(); }\nexport { one };\n",
            ),
            full(
                "the barrel's target exports another function",
                "a.ts",
                "export function one() { return 1; }\nexport function late() { return 3; }\n",
            ),
        ],
    );
}

/// What a glob inside a block provides is held under where the glob is written,
/// so an edit above it in the same file moves the entry.
#[test]
fn a_rust_block_glob_moves_with_its_file() {
    edits_equal_a_cold_index(
        &[
            ("src/lib.rs", "mod kinds;\nmod user;\n"),
            ("src/kinds.rs", "pub enum Kind { A }\npub fn make() {}\n"),
            (
                "src/user.rs",
                "pub fn one() {\n    use crate::kinds::*;\n    make();\n}\npub fn make() {}\n",
            ),
        ],
        &[
            delta(
                "a comment above the glob",
                "src/user.rs",
                "// a longer first line\npub fn one() {\n    use crate::kinds::*;\n    make();\n}\npub fn make() {}\n",
            ),
            full(
                "the glob moves out of the block",
                "src/user.rs",
                "// a longer first line\nuse crate::kinds::*;\npub fn one() {\n    make();\n}\npub fn make() {}\n",
            ),
            full(
                "and back",
                "src/user.rs",
                "// a longer first line\npub fn one() {\n    use crate::kinds::*;\n    make();\n}\npub fn make() {}\n",
            ),
            delta(
                "a comment below it",
                "src/user.rs",
                "// a longer first line\npub fn one() {\n    use crate::kinds::*;\n    make();\n}\npub fn make() {}\n// end\n",
            ),
        ],
    );
}

/// An edit is often seen before it parses. A Rust file no other file globs,
/// in a crate no other crate globs, takes and loses a syntax error alone.
#[test]
fn a_rust_file_that_stops_parsing_for_a_while() {
    edits_equal_a_cold_index(
        &[
            ("src/lib.rs", "mod a;\nmod b;\nmod globbed;\nmod user;\n"),
            ("src/a.rs", "pub fn one() -> i32 {\n    two()\n}\npub fn two() -> i32 {\n    2\n}\n#[cfg(test)]\nmod tests {\n    use super::*;\n    #[test]\n    fn t() {\n        one();\n    }\n}\n"),
            ("src/b.rs", "pub fn b() -> i32 {\n    crate::a::one()\n}\n"),
            ("src/globbed.rs", "pub fn shared() -> i32 {\n    1\n}\npub fn more() -> i32 {\n    2\n}\n"),
            ("src/user.rs", "use crate::globbed::*;\npub fn u() -> i32 {\n    shared() + missing()\n}\n"),
        ],
        &[
            delta("an error in a body", "src/a.rs", "pub fn one() -> i32 {\n    let x = (1 + ;\n    two()\n}\npub fn two() -> i32 {\n    2\n}\n#[cfg(test)]\nmod tests {\n    use super::*;\n    #[test]\n    fn t() {\n        one();\n    }\n}\n"),
            delta("a second broken file", "src/b.rs", "pub fn b() -> i32 {\n    let y = (;\n    crate::a::one()\n}\n"),
            delta("the first one mended", "src/a.rs", "pub fn one() -> i32 {\n    two()\n}\npub fn two() -> i32 {\n    2\n}\n#[cfg(test)]\nmod tests {\n    use super::*;\n    #[test]\n    fn t() {\n        one();\n    }\n}\n"),
            delta("the second one mended", "src/b.rs", "pub fn b() -> i32 {\n    crate::a::one()\n}\n"),
            full("a globbed file breaks", "src/globbed.rs", "pub fn shared() -> i32 {\n    let x = (1 + ;\n    1\n}\npub fn more() -> i32 {\n    2\n}\n"),
            delta("a globbed file stays broken", "src/globbed.rs", "pub fn shared() -> i32 {\n    let x = (11 + ;\n    1\n}\npub fn more() -> i32 {\n    2\n}\n"),
            full("a globbed file is mended", "src/globbed.rs", "pub fn shared() -> i32 {\n    1\n}\npub fn more() -> i32 {\n    2\n}\n"),
        ],
    );
}

/// The part of a script the parser could not read may hold a declaration, which
/// only the file itself asks about, or `__all__`, which a star import does.
#[test]
fn a_script_that_stops_parsing_for_a_while() {
    edits_equal_a_cold_index(
        &[
            ("lone.py", "def lone():\n    return gone()\n"),
            ("m.py", "def shared():\n    return 1\n"),
            (
                "star.py",
                "from m import *\n\n\ndef g():\n    shared()\n    other()\n",
            ),
            ("t.ts", "export function t() { return gone(); }\n"),
            (
                "u.ts",
                "import { t } from './t';\nexport function u() { return t(); }\n",
            ),
        ],
        &[
            delta(
                "a Python file breaks",
                "lone.py",
                "def lone():\n    return gone()\n\n\nx = = (\n",
            ),
            delta(
                "a Python file is mended",
                "lone.py",
                "def lone():\n    return gone()\n",
            ),
            full(
                "a starred file breaks",
                "m.py",
                "def shared():\n    return 1\n\n\nx = = (\n",
            ),
            full(
                "a starred file is mended",
                "m.py",
                "def shared():\n    return 1\n",
            ),
            delta(
                "a TypeScript file breaks",
                "t.ts",
                "export function t() { return gone(); }\nlet = = (;\n",
            ),
            delta(
                "a TypeScript file is mended",
                "t.ts",
                "export function t() { return gone(); }\n",
            ),
        ],
    );
}

/// A Go file's parse state decides for its package, whether or not the error
/// can hide a name.
#[test]
fn a_go_file_that_stops_parsing_for_a_while() {
    let whole = "package p\n\ntype T struct{}\n\nfunc (t T) Run() int { return 1 }\n\nfunc F() int {\n\tt := T{}\n\treturn t.Run()\n}\n";
    edits_equal_a_cold_index(
        &[
            ("p/a.go", whole),
            ("p/b.go", "package p\n\nfunc G() int {\n\tt := T{}\n\treturn t.Run() + F()\n}\n"),
        ],
        &[
            full("an error with no name in it", "p/a.go", "package p\n\ntype T struct{}\n\nfunc (t T) Run() int { return 1 }\n\nfunc F() int {\n\tt := T{}\n\treturn t.Run() + )\n}\n"),
            full("mended", "p/a.go", whole),
        ],
    );
}

/// The manifests of crates that sit side by side, each with those it needs.
fn crates(dirs: &[(&str, &[&str])]) -> ProjectManifests {
    let rust_crates = dirs
        .iter()
        .map(|(dir, needs)| {
            let mut toml = format!("[package]\nname = \"{dir}\"\n[dependencies]\n");
            for name in *needs {
                toml.push_str(&format!("{name} = {{ path = \"../{name}\" }}\n"));
            }
            devmap_extract::gomod::parse_cargo_manifest(dir, &toml)
                .unwrap()
                .package
                .unwrap()
        })
        .collect();
    ProjectManifests {
        rust_crates,
        ..ProjectManifests::default()
    }
}

/// A crate with a file the parser could not read may export any macro, so what
/// `noop!` means in a crate that globs it hangs on a file neither names.
#[test]
fn a_file_of_a_globbed_crate_that_stops_parsing() {
    let part = "pub fn part() -> i32 {\n    1\n}\n";
    let broken = "pub fn part() -> i32 {\n    let x = (1 + ;\n    1\n}\n";
    let user = "macro_rules! noop { () => {}; }\nuse dep::api::*;\npub fn f() {\n    noop!();\n    shared();\n}\n";
    let files = [
        ("app/src/lib.rs", user),
        ("dep/src/lib.rs", "pub mod api;\nmod part;\nmod other;\n"),
        ("dep/src/api.rs", "pub fn shared() {}\n"),
        ("dep/src/part.rs", part),
        ("dep/src/other.rs", "pub fn other() {}\n"),
        ("lone/src/lib.rs", part),
    ];
    edits_equal_a_cold_index_of(
        &crates(&[("app", &["dep"]), ("dep", &[]), ("lone", &[])]),
        &files,
        &[
            delta("a crate nobody globs breaks", "lone/src/lib.rs", broken),
            full("a globbed crate breaks", "dep/src/part.rs", broken),
            delta(
                "in a second file",
                "dep/src/other.rs",
                "pub fn other() { let y = (; }\n",
            ),
            delta("the first is mended", "dep/src/part.rs", part),
            full("and the second", "dep/src/other.rs", "pub fn other() {}\n"),
            delta("a crate nobody globs is mended", "lone/src/lib.rs", part),
        ],
    );
}

/// The same through `#[macro_use] extern crate`, with no glob at all.
#[test]
fn a_file_of_a_macro_use_crate_that_stops_parsing() {
    let part = "pub fn part() -> i32 {\n    1\n}\n";
    edits_equal_a_cold_index_of(
        &crates(&[("app", &["dep"]), ("dep", &[])]),
        &[
            ("app/src/lib.rs", "#[macro_use]\nextern crate dep;\nmacro_rules! noop { () => {}; }\npub fn f() {\n    noop!();\n    g();\n}\npub fn g() {}\n"),
            ("dep/src/lib.rs", "mod part;\npub fn shared() {}\n"),
            ("dep/src/part.rs", part),
        ],
        &[
            full("breaks", "dep/src/part.rs", "pub fn part() -> i32 {\n    let x = (1 + ;\n    1\n}\n"),
            full("mended", "dep/src/part.rs", part),
        ],
    );
}

/// A path that starts at this crate leads into another where a `#[path]` module
/// is that crate's file, so the glob asks the other crate too. A root the index
/// does not follow there may bring anything, whatever state the crate is in.
#[test]
fn a_file_of_a_crate_globbed_by_a_local_path_that_stops_parsing() {
    let part = "pub fn part() -> i32 {\n    1\n}\n";
    let broken = "pub fn part() -> i32 {\n    let x = (1 + ;\n    1\n}\n";
    let module = "#[path = \"../../dep/src/api.rs\"]\nmod common;\n";
    let user = "macro_rules! noop { () => {}; }\npub fn g() {}\npub fn f() {\n    noop!();\n    shared();\n    g();\n}\n";
    let root = format!("{module}use crate::common::*;\n{user}");
    let own = format!("{module}use self::common::*;\n{user}");
    let parent = format!("{module}mod user;\n");
    let child = format!("use super::common::*;\n{user}");
    let core = format!("extern crate dep as core;\nuse core::api::*;\n{user}");
    type Kind = fn(&'static str, &'static str, &'static str) -> Edit;
    let cases: [(&str, &str, &str, Kind); 4] = [
        ("crate", &root, "", full),
        ("super", &parent, &child, full),
        ("self", &own, "", delta),
        ("core", &core, "", delta),
    ];
    for (glob, lib, child, kind) in cases {
        eprintln!("globbed through `{glob}`");
        edits_equal_a_cold_index_of(
            &crates(&[("app", &["dep"]), ("dep", &[])]),
            &[
                ("app/src/lib.rs", lib),
                ("app/src/user.rs", child),
                ("dep/src/lib.rs", "pub mod api;\nmod part;\n"),
                ("dep/src/api.rs", "pub fn shared() {}\n"),
                ("dep/src/part.rs", part),
            ],
            &[
                kind("the crate breaks", "dep/src/part.rs", broken),
                kind("the crate is mended", "dep/src/part.rs", part),
            ],
        );
    }
}

/// A stray character at every place of every file: whatever the update accepts,
/// breaking the file and mending it, equals a cold index.
#[test]
fn a_stray_character_anywhere_equals_a_cold_index_or_is_refused() {
    let files: &Files = &[
        ("app/src/lib.rs", "mod a;\nmod g;\nuse crate::g::*;\nuse dep::api::*;\nmacro_rules! noop { () => {}; }\npub fn f() {\n    noop!();\n    shared();\n    made();\n    a::one();\n}\n"),
        ("app/src/a.rs", "pub fn one() -> i32 {\n    two()\n}\nfn two() -> i32 {\n    2\n}\n"),
        ("app/src/g.rs", "pub fn made() {}\n"),
        ("dep/src/lib.rs", "pub mod api;\nmod part;\n"),("dep/src/api.rs", "pub fn shared() {}\n"),
        ("dep/src/part.rs", "pub fn part() {}\n"),
        ("p/a.go", "package p\n\ntype T struct{ n int }\n\nfunc (t T) Run() int { return t.n }\n"),
        ("p/b.go", "package p\n\nfunc F() int {\n\tt := T{}\n\treturn t.Run()\n}\n"),
        ("m.py", "import os\n\n\ndef shared():\n    return os.getcwd()\n"),
        ("star.py", "from m import *\n\n\ndef g():\n    return shared()\n"),
        ("t.ts", "export function t() { return gone(); }\n"),
        ("u.ts", "import { t } from './t';\nexport function u() { return t(); }\n"),
    ];
    let manifests = crates(&[("app", &["dep"]), ("dep", &[])]);
    let mut corpus: Vec<Extraction> = files.iter().map(|(p, t)| extract_file(p, t)).collect();
    corpus.sort_by(|a, b| a.file_path.cmp(&b.file_path));
    let whole = indexed(&corpus, &manifests);
    let same = |warm: &Resolver, cold: &Resolver, corpus: &[Extraction], what: &str| {
        assert_eq!(
            warm.bucket_fingerprints_sorted(),
            cold.bucket_fingerprints_sorted(),
            "{what}: index tables"
        );
        assert_eq!(
            resolved(warm, corpus),
            resolved(cold, corpus),
            "{what}: graph"
        );
    };
    let mut broken_and_accepted = BTreeMap::<&str, usize>::new();
    for (path, text) in files {
        let at = corpus
            .iter()
            .position(|ext| ext.file_path == *path)
            .unwrap();
        for offset in 0..=text.len() {
            for stray in ["(", ")", "}", ";", "\""] {
                let what = format!("{path} with {stray} at {offset}");
                let (before, after) = text.split_at(offset);
                let next = extract_file(path, &format!("{before}{stray}{after}"));
                let clean = matches!(
                    next.parse_outcome,
                    devmap_extract::model::ParseOutcome::Clean
                );
                let prior = std::mem::replace(&mut corpus[at], next.clone());
                let cold = indexed(&corpus, &manifests);
                let mut warm = indexed_like(&whole, &manifests);
                let edit = [next];
                if let DeltaIndexOutcome::Applied { .. } =
                    warm.update_extractions_delta(&edit, std::slice::from_ref(&prior), &[])
                {
                    same(&warm, &cold, &corpus, &what);
                    if !clean {
                        *broken_and_accepted.entry(path).or_default() += 1;
                    }
                }
                let mut warm = cold;
                let [next] = edit;
                corpus[at] = prior.clone();
                if let DeltaIndexOutcome::Applied { .. } =
                    warm.update_extractions_delta(&[prior], &[next], &[])
                {
                    same(&warm, &whole, &corpus, &format!("{what}, mended"));
                }
            }
        }
    }
    for path in ["app/src/a.rs", "app/src/lib.rs", "star.py", "t.ts"] {
        assert!(
            broken_and_accepted.contains_key(path),
            "no syntax error of {path} was taken: {broken_and_accepted:?}"
        );
    }
}

/// Two files edited in one update, in either order: while the first is indexed
/// again the second must not read as a file that is gone.
#[test]
fn any_two_files_edited_together_equal_a_cold_index() {
    let files: &Files = &[
        ("app/src/lib.rs", "mod a;\nmod b;\nmod c;\nmod d;\nuse dep::api::*;\nmacro_rules! noop { () => {}; }\npub fn top() {\n    noop!();\n    shared();\n    a::f();\n}\n"),
        ("app/src/a.rs", "use crate::b::*;\nmacro_rules! noop { () => {}; }\npub fn g() {}\npub fn f() {\n    noop!();\n    g();\n    q();\n}\n"),
        ("app/src/b.rs", "pub fn q() {}\n"),
        ("app/src/c.rs", "pub use crate::b::*;\n"),
        ("app/src/d.rs", "use super::c::*;\nmacro_rules! noop { () => {}; }\npub fn h() {\n    noop!();\n    q();\n}\n"),
        ("dep/src/lib.rs", "pub mod api;\n"),
        ("dep/src/api.rs", "pub fn shared() {}\n"),
        ("p/a.go", "package p\n\ntype T struct{ n int }\n\nfunc (t T) Run() int { return t.n }\n"),
        ("p/b.go", "package p\n\nfunc F() int {\n\tt := T{}\n\treturn t.Run()\n}\n"),
        ("m.py", "import os\n\n\nclass M:\n    def run(self):\n        return os.getcwd()\n\n\ndef shared():\n    return M()\n"),
        ("star.py", "from m import *\n\n\ndef g():\n    return shared().run()\n"),
        ("sub.py", "from star import shared, M\n\n\nclass N(M):\n    pass\n\n\ndef h():\n    N().run()\n    return shared()\n"),
        ("t.ts", "export class T { run() { return 1; } }\nexport function t() { return new T(); }\n"),
        ("u.ts", "export * from './t';\nexport function u() { return 1; }\n"),
        ("v.ts", "import { t, T } from './u';\nclass V extends T {}\nexport function v() { new V().run(); return t().run(); }\n"),
    ];
    let manifests = crates(&[("app", &["dep"]), ("dep", &[])]);
    let mut corpus: Vec<Extraction> = files.iter().map(|(p, t)| extract_file(p, t)).collect();
    corpus.sort_by(|a, b| a.file_path.cmp(&b.file_path));
    let whole = indexed(&corpus, &manifests);
    // A new line above moves every site and publishes the same names.
    let moved = |path: &str| {
        let text = files.iter().find(|(file, _)| *file == path).unwrap().1;
        extract_file(path, &format!("\n{text}"))
    };
    let mut wrong = Vec::new();
    for first in 0..corpus.len() {
        for second in (0..corpus.len()).filter(|second| *second != first) {
            let prior = [corpus[first].clone(), corpus[second].clone()];
            let next = [moved(&prior[0].file_path), moved(&prior[1].file_path)];
            let what = format!("{} then {}", next[0].file_path, next[1].file_path);
            let mut warm = indexed_like(&whole, &manifests);
            let outcome = warm.update_extractions_delta(&next, &prior, &[]);
            assert!(
                matches!(outcome, DeltaIndexOutcome::Applied { .. }),
                "{what}: {outcome:?}"
            );
            let mut after = corpus.clone();
            [after[first], after[second]] = next;
            let cold = indexed(&after, &manifests);
            if warm.bucket_fingerprints_sorted() != cold.bucket_fingerprints_sorted() {
                wrong.push(format!("{what}: index tables"));
            }
            if resolved(&warm, &after) != resolved(&cold, &after) {
                wrong.push(format!("{what}: graph"));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// A copy of `resolver`, by way of its snapshot.
fn indexed_like(resolver: &Resolver, manifests: &ProjectManifests) -> Resolver {
    let bytes = resolver.to_snapshot_bytes().unwrap();
    Resolver::from_snapshot_bytes(&bytes, manifests).unwrap_or_else(|why| panic!("{why}"))
}
