//! `resolve_name` for the JVM family: one table per rank, and the precedence of
//! each adjacent pair of ranks (`docs/devmap/design/jvm-scope-import-model.md`,
//! section 3.3), plus the probe expectations the design maps to it.
//!
//! Every case is `(label, file, near, enclosing, name, namespace, expected)`:
//! the site is the first occurrence of `near` in `file`, so a case reads as the
//! source it resolves in. Nothing here goes through the resolution ladder:
//! these are verdicts of the owner, not edges.

use super::*;
use devmap_extract::extract_file;

struct Corpus {
    resolver: Resolver,
    sources: Vec<(String, String)>,
}

fn corpus(files: &[(&str, &str)]) -> Corpus {
    let extractions: Vec<_> = files
        .iter()
        .map(|(path, source)| extract_file(path, source))
        .collect();
    let mut resolver = Resolver::new();
    resolver.index_extractions(&extractions);
    Corpus {
        resolver,
        sources: files
            .iter()
            .map(|(path, source)| ((*path).to_string(), (*source).to_string()))
            .collect(),
    }
}

impl Corpus {
    fn resolve(
        &self,
        file: &str,
        near: &str,
        enclosing: Option<&str>,
        name: &str,
        namespace: Namespace,
    ) -> NameVerdict {
        let source = &self
            .sources
            .iter()
            .find(|(path, _)| path == file)
            .unwrap_or_else(|| panic!("no file {file}"))
            .1;
        let byte_offset = source
            .find(near)
            .unwrap_or_else(|| panic!("{file} has no {near:?}"));
        let language = if file.ends_with(".java") {
            "java"
        } else if file.ends_with(".scala") {
            "scala"
        } else {
            "kotlin"
        };
        self.resolver.resolve_name(
            &NameSite {
                file,
                language,
                enclosing,
                byte_offset,
                call: false,
            },
            name,
            namespace,
        )
    }
}

fn decl(file: &str, path: &str) -> NameVerdict {
    NameVerdict::Decl(id(file, path))
}

fn id(file: &str, path: &str) -> DeclId {
    DeclId {
        file: Arc::from(file),
        path: Arc::from(path),
    }
}

fn external(fqn: &str) -> NameVerdict {
    NameVerdict::External(fqn.to_string())
}

type Case<'a> = (
    &'a str,
    &'a str,
    &'a str,
    Option<&'a str>,
    &'a str,
    Namespace,
    NameVerdict,
);

fn run(corpus: &Corpus, cases: &[Case<'_>]) {
    for (label, file, near, enclosing, name, namespace, expected) in cases {
        let found = corpus.resolve(file, near, *enclosing, name, *namespace);
        assert_eq!(&found, expected, "{label}");
    }
}

use Namespace::{Type, Value};

// ------------------------------------------------------------------ rank 2

/// A local beats a member of the same name, in the value namespace; a local
/// class is a type-namespace name; a type name is not hidden by a value local.
#[test]
fn rank_2_locals_beat_everything_below() {
    let c = "package a\n\nfun top(): Int = 1\n\nclass C {\n    fun name(): Int = 1\n    fun run(name: Int): Int {\n        fun top(): Int = 2\n        class Scratch\n        return name + top()\n    }\n    fun other(): Int = name()\n}\n";
    let k = corpus(&[("a/C.kt", c)]);
    run(
        &k,
        &[
            (
                "a parameter and a member of one name: the binding may be in a closed block (V12), so abstain",
                "a/C.kt",
                "return name",
                Some("a/C.kt::C.run"),
                "name",
                Value,
                NameVerdict::MaybeExternal,
            ),
            (
                "a local function beats the top-level one",
                "a/C.kt",
                "return name",
                Some("a/C.kt::C.run"),
                "top",
                Value,
                NameVerdict::Local,
            ),
            (
                "a local class is a type-namespace name",
                "a/C.kt",
                "return name",
                Some("a/C.kt::C.run"),
                "Scratch",
                Type,
                NameVerdict::Local,
            ),
            (
                "outside the callable the member is back",
                "a/C.kt",
                "name()\n}",
                Some("a/C.kt::C.other"),
                "name",
                Value,
                decl("a/C.kt", "C.name"),
            ),
            (
                "a local function is not visible past its callable",
                "a/C.kt",
                "name()\n}",
                Some("a/C.kt::C.other"),
                "top",
                Value,
                decl("a/C.kt", "top"),
            ),
        ],
    );
}

// ------------------------------------------------------------ rank 2 vs 3

#[test]
fn rank_3_enclosing_members_beat_imports_and_the_package() {
    let src = "package p\n\nclass Repo { fun find(): Int = 1 }\nclass Other { fun find(): Int = 2 }\n\nfun make(): Repo = Repo()\n\nopen class Base {\n    fun make(): Other = Other()\n}\n\nclass Sub : Base() {\n    fun use(): Int {\n        val r = make()\n        return r.find()\n    }\n}\n\nclass Host {\n    companion object {\n        fun make(): Other = Other()\n    }\n    fun use(): Int = make().find()\n}\n\nclass C {\n    fun make(): Other = Other()\n    fun use(): Int = make().find()\n    class Inner {\n        fun use(): Int = make().find()\n    }\n}\n";
    let k = corpus(&[("p/Z.kt", src)]);
    run(
        &k,
        &[
            (
                "e1: an inherited member beats the top-level function",
                "p/Z.kt",
                "val r = make()",
                Some("p/Z.kt::Sub.use"),
                "make",
                Value,
                decl("p/Z.kt", "Base.make"),
            ),
            (
                "e5: a companion member beats the top-level function",
                "p/Z.kt",
                "fun use(): Int = make().find()\n}\n\nclass C",
                Some("p/Z.kt::Host.use"),
                "make",
                Value,
                decl("p/Z.kt", "Host.make"),
            ),
            (
                "an own member beats the top-level function",
                "p/Z.kt",
                "fun use(): Int = make().find()\n    class Inner",
                Some("p/Z.kt::C.use"),
                "make",
                Value,
                decl("p/Z.kt", "C.make"),
            ),
            (
                "e4: an outer instance member from a nested class is MaybeExternal (V9: inner or nested is not a fact)",
                "p/Z.kt",
                "fun use(): Int = make().find()\n    }\n}",
                Some("p/Z.kt::C.Inner.use"),
                "make",
                Value,
                NameVerdict::MaybeExternal,
            ),
            (
                "outside any type the top-level function is the one",
                "p/Z.kt",
                "fun make(): Repo = Repo()",
                None,
                "make",
                Value,
                decl("p/Z.kt", "make"),
            ),
        ],
    );
}

#[test]
fn rank_3_an_unresolved_supertype_may_supply_the_name() {
    let src = "package p\n\nimport ext.Foo\n\nfun make(): Int = 1\nfun other(): Int = 1\n\nclass Sub : Foo() {\n    fun use(): Int = make() + other()\n    fun own(): Int = 1\n}\n";
    let k = corpus(&[("p/Z.kt", src)]);
    run(
        &k,
        &[
            (
                "an external supertype may declare `make`: abstain, do not bind the top-level",
                "p/Z.kt",
                "make() + other()",
                Some("p/Z.kt::Sub.use"),
                "make",
                Value,
                NameVerdict::MaybeExternal,
            ),
            (
                "an own member is still found first",
                "p/Z.kt",
                "make() + other()",
                Some("p/Z.kt::Sub.use"),
                "own",
                Value,
                decl("p/Z.kt", "Sub.own"),
            ),
        ],
    );
}

#[test]
fn rank_3_inherited_members_cross_files_and_stop_at_the_walk_bound() {
    let base = "package q\n\nopen class Base {\n    fun shared(): Int = 1\n}\n";
    let mid = "package p\n\nimport q.Base\n\nopen class Mid : Base()\n";
    let sub = "package p\n\nclass Sub : Mid() {\n    fun use(): Int = shared()\n}\n";
    let k = corpus(&[("q/Base.kt", base), ("p/Mid.kt", mid), ("p/Sub.kt", sub)]);
    run(
        &k,
        &[(
            "a member two supertypes up, across packages, through an import",
            "p/Sub.kt",
            "shared()",
            Some("p/Sub.kt::Sub.use"),
            "shared",
            Value,
            decl("q/Base.kt", "Base.shared"),
        )],
    );

    let mut chain = String::from("package p\n\nopen class C0 {\n    fun deep(): Int = 1\n}\n");
    for i in 1..=70 {
        chain.push_str(&format!("open class C{i} : C{}()\n", i - 1));
    }
    chain.push_str("class Leaf : C70() {\n    fun use(): Int = deep()\n}\n");
    let k = corpus(&[("p/Chain.kt", chain.as_str())]);
    run(
        &k,
        &[(
            "a chain past the inheritance bound (64) is not followed: abstain, never wrong",
            "p/Chain.kt",
            "deep()\n}",
            Some("p/Chain.kt::Leaf.use"),
            "deep",
            Value,
            NameVerdict::MaybeExternal,
        )],
    );
}

#[test]
fn rank_3_a_heritage_cycle_terminates() {
    let src = "package p\n\nopen class A : B()\nopen class B : A() {\n    fun use(): Int = missing()\n}\n";
    let k = corpus(&[("p/Cyc.kt", src)]);
    let found = k.resolve(
        "p/Cyc.kt",
        "missing()",
        Some("p/Cyc.kt::B.use"),
        "missing",
        Value,
    );
    assert!(
        matches!(found, NameVerdict::MaybeExternal | NameVerdict::Unbound),
        "{found:?}"
    );
}

// ------------------------------------------------------------ rank 3 vs 4

#[test]
fn rank_3_a_nested_type_beats_an_explicit_import_of_the_name() {
    let outer = "package a\n\nclass Outer {\n    class Repo\n    fun f(r: Repo): Int = 1\n}\n";
    let user = "package b\n\nimport ext.Repo\n\nclass Own {\n    class Repo\n    fun f(r: Repo): Int = 1\n}\n\nfun g(r: Repo): Int = 1\n";
    let factory = "package a\n\nimport ext.*\n\nfun make(): Repo = TODO()\n";
    let k = corpus(&[
        ("a/Outer.kt", outer),
        ("b/Own.kt", user),
        ("a/F.kt", factory),
    ]);
    run(
        &k,
        &[
            (
                "inside Own the nested Repo wins over the imported ext.Repo",
                "b/Own.kt",
                "fun f(r: Repo)",
                Some("b/Own.kt::Own.f"),
                "Repo",
                Type,
                decl("b/Own.kt", "Own.Repo"),
            ),
            (
                "outside it the import names the type",
                "b/Own.kt",
                "fun g(r: Repo)",
                None,
                "Repo",
                Type,
                external("ext.Repo"),
            ),
            (
                "base_nested: a nested class is never a top-level spelling; `import ext.*` makes it MaybeExternal",
                "a/F.kt",
                "fun make",
                None,
                "Repo",
                Type,
                NameVerdict::MaybeExternal,
            ),
        ],
    );
}

// ------------------------------------------------------------ rank 4

#[test]
fn rank_4_explicit_imports() {
    let a = "package a\n\nclass Repo {\n    fun find(): Int = 1\n}\nclass Foo {\n    fun go(): Int = 1\n}\nobject Util {\n    fun go(): Int = 1\n}\nclass Outer {\n    class Inner\n}\nfun make(): Int = 1\n";
    let b = "package b\n\nclass Result\n";
    let c = "package c\n\nclass Result\n";
    let user = "package u\n\nimport a.Repo\nimport a.Foo as F\nimport a.Util.go\nimport a.Outer.Inner\nimport a.make\nimport b.Result\nimport ext.Task\nimport ext.Task as ExtTask\n\nfun run(r: Repo, f: F): Int = go() + make()\n";
    let k = corpus(&[
        ("a/A.kt", a),
        ("b/B.kt", b),
        ("c/C.kt", c),
        ("u/U.kt", user),
    ]);
    let site = Some("u/U.kt::run");
    run(
        &k,
        &[
            (
                "import a.Repo",
                "u/U.kt",
                "fun run",
                site,
                "Repo",
                Type,
                decl("a/A.kt", "Repo"),
            ),
            (
                "j5: an alias names the declaration, not the alias",
                "u/U.kt",
                "fun run",
                site,
                "F",
                Type,
                decl("a/A.kt", "Foo"),
            ),
            (
                "j5: the declared name is not bound by an aliased import",
                "u/U.kt",
                "fun run",
                site,
                "Foo",
                Type,
                NameVerdict::Unbound,
            ),
            (
                "j2: a member of an object imported by name",
                "u/U.kt",
                "fun run",
                site,
                "go",
                Value,
                decl("a/A.kt", "Util.go"),
            ),
            (
                "j4: a nested class imported by name",
                "u/U.kt",
                "fun run",
                site,
                "Inner",
                Type,
                decl("a/A.kt", "Outer.Inner"),
            ),
            (
                "a top-level function imported by name",
                "u/U.kt",
                "fun run",
                site,
                "make",
                Value,
                decl("a/A.kt", "make"),
            ),
            (
                "r6: the explicit import selects one of two same-named classes",
                "u/U.kt",
                "fun run",
                site,
                "Result",
                Type,
                decl("b/B.kt", "Result"),
            ),
            (
                "an import the index does not declare is external, whatever files exist",
                "u/U.kt",
                "fun run",
                site,
                "Task",
                Type,
                external("ext.Task"),
            ),
            (
                "an aliased external import",
                "u/U.kt",
                "fun run",
                site,
                "ExtTask",
                Type,
                external("ext.Task"),
            ),
            (
                "a function path is not a type: the type namespace skips it",
                "u/U.kt",
                "fun run",
                site,
                "make",
                Type,
                NameVerdict::Unbound,
            ),
        ],
    );
}

/// Two explicit imports of one simple name naming different paths tie.
#[test]
fn rank_4_two_imports_of_one_name_tie() {
    let a = "package a\n\nclass Repo\n";
    let b = "package b\n\nclass Repo\n";
    let user = "package u\n\nimport a.Repo\nimport b.Repo\n\nfun run(r: Repo): Int = 1\n";
    let k = corpus(&[("a/A.kt", a), ("b/B.kt", b), ("u/U.kt", user)]);
    let found = k.resolve("u/U.kt", "fun run", Some("u/U.kt::run"), "Repo", Type);
    assert_eq!(
        found,
        NameVerdict::Ambiguous(vec![id("a/A.kt", "Repo"), id("b/B.kt", "Repo")])
    );
}

/// Java: a single-type import, a static import of a member, and a Kotlin class
/// imported from Java (the JVM realm is one table).
#[test]
fn rank_4_java_imports_and_the_kotlin_realm() {
    let task = "package a;\n\npublic class Task {\n    public int find() { return 1; }\n}\n";
    let util = "package a;\n\npublic class B {\n    public static int c() { return 1; }\n}\n";
    let foo = "package k\n\nclass Foo {\n    fun go(): Int = 1\n}\n";
    let user = "package b;\n\nimport a.Task;\nimport static a.B.c;\nimport static org.junit.Assert.assertTrue;\nimport k.Foo;\n\npublic class M {\n    int run(Task t, Foo f) { return c(); }\n}\n";
    let k = corpus(&[
        ("a/Task.java", task),
        ("a/B.java", util),
        ("k/Foo.kt", foo),
        ("b/M.java", user),
    ]);
    let site = Some("b/M.java::M.run");
    run(
        &k,
        &[
            (
                "r3: a Java import of a Java class",
                "b/M.java",
                "int run",
                site,
                "Task",
                Type,
                decl("a/Task.java", "Task"),
            ),
            (
                "j3: a static import of a member",
                "b/M.java",
                "int run",
                site,
                "c",
                Value,
                decl("a/B.java", "B.c"),
            ),
            (
                "an external static import",
                "b/M.java",
                "int run",
                site,
                "assertTrue",
                Value,
                external("org.junit.Assert.assertTrue"),
            ),
            (
                "j6: a Java import of a Kotlin class",
                "b/M.java",
                "int run",
                site,
                "Foo",
                Type,
                decl("k/Foo.kt", "Foo"),
            ),
        ],
    );
}

/// j10: a Kotlin `typealias` is emitted as a symbol, so `import a.Foo`
/// resolves directly to `lib/Aliases.kt::Foo` (never `External` and never
/// stem-bound to `impl/Foo.kt`), while an unemitted name in an indexed repo
/// package (`a.Unemitted`) stays `MaybeExternal` rather than `External`.
#[test]
fn rank_4_a_typealias_import_is_not_external_until_v5() {
    let alias = "package a\n\ntypealias Foo = a.impl.Foo\n";
    let foo = "package a.impl\n\nclass Foo {\n    fun go(): Int = 1\n}\n";
    let user =
        "package b\n\nimport a.Foo\nimport a.Unemitted\n\nfun run(f: Foo): Int = f.go() + Unemitted\n";
    let k = corpus(&[
        ("lib/Aliases.kt", alias),
        ("impl/Foo.kt", foo),
        ("app/M.kt", user),
    ]);
    let found = k.resolve("app/M.kt", "fun run", Some("app/M.kt::run"), "Foo", Type);
    assert_eq!(found, decl("lib/Aliases.kt", "Foo"));
    let prop = k.resolve(
        "app/M.kt",
        "fun run",
        Some("app/M.kt::run"),
        "Unemitted",
        Value,
    );
    assert_eq!(prop, NameVerdict::MaybeExternal);
}

// ------------------------------------------------------------ rank 4 vs 5

#[test]
fn rank_4_beats_rank_5_an_import_beats_the_same_package() {
    let same = "package c\n\nclass Repo {\n    fun find(): Int = 1\n}\n";
    let other = "package a\n\nclass Repo {\n    fun find(): Int = 2\n}\n";
    let user = "package c\n\nimport a.Repo\n\nfun run(r: Repo): Int = 1\n";
    let ext = "package c\n\nimport ext.Repo\n\nfun run2(r: Repo): Int = 1\n";
    let k = corpus(&[
        ("c/Repo.kt", same),
        ("a/Repo.kt", other),
        ("c/U.kt", user),
        ("c/E.kt", ext),
    ]);
    run(
        &k,
        &[
            (
                "an explicit repo import beats the same package's class",
                "c/U.kt",
                "fun run",
                Some("c/U.kt::run"),
                "Repo",
                Type,
                decl("a/Repo.kt", "Repo"),
            ),
            (
                "s5: an explicit external import beats the same package",
                "c/E.kt",
                "fun run2",
                Some("c/E.kt::run2"),
                "Repo",
                Type,
                external("ext.Repo"),
            ),
        ],
    );
}

// ------------------------------------------------------------ rank 5

#[test]
fn rank_5_same_package_across_files_overloads_and_modules() {
    let r1 = "package a\n\nclass Repo\nfun go(): Int = 1\n";
    let r2 = "package a\n\nfun go(x: Int): Int = x\n";
    let user = "package a\n\nfun run(r: Repo): Int = go()\n";
    let k = corpus(&[("x/R1.kt", r1), ("y/R2.kt", r2), ("z/U.kt", user)]);
    let site = Some("z/U.kt::run");
    run(
        &k,
        &[
            (
                "a class of the same package in another file, in another directory",
                "z/U.kt",
                "fun run",
                site,
                "Repo",
                Type,
                decl("x/R1.kt", "Repo"),
            ),
            (
                "functions of one name in two files are an overload set",
                "z/U.kt",
                "fun run",
                site,
                "go",
                Value,
                NameVerdict::Overloads(vec![id("x/R1.kt", "go"), id("y/R2.kt", "go")]),
            ),
        ],
    );

    // r7: one `a.Result` in each of two Gradle modules; the importer's module wins.
    let result = "package a\n\nclass Result {\n    fun find(): Int = 1\n}\n";
    let m = "package a\n\nimport a.Result\n\nfun run(r: Result): Int = r.find()\n";
    let k = corpus(&[
        ("m1/src/main/kotlin/a/Result.kt", result),
        ("m2/src/main/kotlin/a/Result.kt", result),
        ("m1/src/main/kotlin/a/M.kt", m),
        ("loose/Other.kt", m),
    ]);
    run(
        &k,
        &[
            (
                "r7: the importer's own module wins",
                "m1/src/main/kotlin/a/M.kt",
                "fun run",
                Some("m1/src/main/kotlin/a/M.kt::run"),
                "Result",
                Type,
                decl("m1/src/main/kotlin/a/Result.kt", "Result"),
            ),
            (
                "Q5: no derivable module leaves the tie ambiguous",
                "loose/Other.kt",
                "fun run",
                Some("loose/Other.kt::run"),
                "Result",
                Type,
                NameVerdict::Ambiguous(vec![
                    id("m1/src/main/kotlin/a/Result.kt", "Result"),
                    id("m2/src/main/kotlin/a/Result.kt", "Result"),
                ]),
            ),
        ],
    );
}

// ------------------------------------------------------------ rank 5 vs 6

#[test]
fn rank_5_beats_rank_6_the_package_beats_a_star() {
    let own = "package c\n\nclass Repo\n";
    let star = "package b\n\nclass Repo\nclass OnlyStar\n";
    let user = "package c\n\nimport b.*\n\nfun run(r: Repo, o: OnlyStar): Int = 1\n";
    let k = corpus(&[("c/Repo.kt", own), ("b/B.kt", star), ("c/U.kt", user)]);
    let site = Some("c/U.kt::run");
    run(
        &k,
        &[
            (
                "the same package's class beats the star's",
                "c/U.kt",
                "fun run",
                site,
                "Repo",
                Type,
                decl("c/Repo.kt", "Repo"),
            ),
            (
                "a name only the star declares is the star's",
                "c/U.kt",
                "fun run",
                site,
                "OnlyStar",
                Type,
                decl("b/B.kt", "OnlyStar"),
            ),
        ],
    );
}

// ------------------------------------------------------------ rank 6

#[test]
fn rank_6_star_imports() {
    let a = "package a\n\nclass Repo\nclass Both\n";
    let b = "package b\n\nclass Both\nclass Helper {\n    fun help(): Int = 1\n}\n";
    let one = "package c\n\nimport a.*\n\nfun run(r: Repo): Int = 1\n";
    let unindexed =
        "package c\n\nimport a.*\nimport ext.*\n\nfun run(r: Repo, x: Unknown): Int = 1\n";
    let two = "package c\n\nimport a.*\nimport b.*\n\nfun run(r: Both): Int = 1\n";
    let explicit = "package c\n\nimport a.Repo\nimport b.*\n\nfun run(r: Repo): Int = 1\n";
    let k = corpus(&[
        ("a/A.kt", a),
        ("b/B.kt", b),
        ("c/One.kt", one),
        ("c/Unindexed.kt", unindexed),
        ("c/Two.kt", two),
        ("c/Explicit.kt", explicit),
    ]);
    run(
        &k,
        &[
            (
                "one star, one declaration, no unindexed star",
                "c/One.kt",
                "fun run",
                Some("c/One.kt::run"),
                "Repo",
                Type,
                decl("a/A.kt", "Repo"),
            ),
            (
                "a repo declaration plus an unindexed star may be shadowed by the library",
                "c/Unindexed.kt",
                "fun run",
                Some("c/Unindexed.kt::run"),
                "Repo",
                Type,
                NameVerdict::MaybeExternal,
            ),
            (
                "two stars declaring one name tie",
                "c/Two.kt",
                "fun run",
                Some("c/Two.kt::run"),
                "Both",
                Type,
                NameVerdict::Ambiguous(vec![id("a/A.kt", "Both"), id("b/B.kt", "Both")]),
            ),
            (
                "s1: an explicit import beats a star of another package",
                "c/Explicit.kt",
                "fun run",
                Some("c/Explicit.kt::run"),
                "Repo",
                Type,
                decl("a/A.kt", "Repo"),
            ),
        ],
    );
}

/// The Java on-demand forms: `import p.*`, `import static p.U.*`, and an
/// explicit static import of an external name beside a star of a repo package.
#[test]
fn rank_6_java_on_demand_imports() {
    let helper =
        "package a;\n\npublic class Helper {\n    public static int help() { return 1; }\n}\n";
    let util = "package a;\n\npublic class U {\n    public static int m() { return 1; }\n}\n";
    let user = "package c;\n\nimport a.*;\nimport static a.U.*;\nimport static org.junit.Assert.help;\n\npublic class M {\n    int run() { return Helper.help() + m(); }\n}\n";
    let k = corpus(&[
        ("a/Helper.java", helper),
        ("a/U.java", util),
        ("c/M.java", user),
    ]);
    let site = Some("c/M.java::M.run");
    run(
        &k,
        &[
            (
                "s3: the type is the star's even beside an external static import",
                "c/M.java",
                "int run",
                site,
                "Helper",
                Type,
                decl("a/Helper.java", "Helper"),
            ),
            (
                "a static star imports the members of a type",
                "c/M.java",
                "int run",
                site,
                "m",
                Value,
                decl("a/U.java", "U.m"),
            ),
            (
                "an explicit static import of an external member names no type",
                "c/M.java",
                "int run",
                site,
                "help",
                Value,
                external("org.junit.Assert.help"),
            ),
        ],
    );
}

// ------------------------------------------------------------ rank 6 vs 7

#[test]
fn rank_6_beats_rank_7_a_star_beats_a_default_import() {
    let a = "package a\n\nclass List\nclass Result\n";
    let star = "package c\n\nimport a.*\n\nfun run(l: List, r: Result, s: String): Int = 1\n";
    let explicit = "package c\n\nimport a.Result\n\nfun run2(r: Result): Int = 1\n";
    let k = corpus(&[("a/A.kt", a), ("c/S.kt", star), ("c/E.kt", explicit)]);
    run(
        &k,
        &[
            (
                "a star's List beats kotlin.collections.List",
                "c/S.kt",
                "fun run",
                Some("c/S.kt::run"),
                "List",
                Type,
                decl("a/A.kt", "List"),
            ),
            (
                "a name the star does not declare falls to the default import",
                "c/S.kt",
                "fun run",
                Some("c/S.kt::run"),
                "String",
                Type,
                external("kotlin.String"),
            ),
            (
                "z3: an explicit import beats the default `Result`",
                "c/E.kt",
                "fun run2",
                Some("c/E.kt::run2"),
                "Result",
                Type,
                decl("a/A.kt", "Result"),
            ),
        ],
    );
}

// ------------------------------------------------------------ rank 7 and 8

#[test]
fn rank_7_default_imports_and_rank_8_unbound() {
    let kotlin = "package p\n\nfun run(): Int = 1\n";
    let java = "package p;\n\npublic class M {\n    int run() { return 1; }\n}\n";
    let star = "package q\n\nimport ext.*\n\nfun run(): Int = 1\n";
    let k = corpus(&[("p/K.kt", kotlin), ("p/M.java", java), ("q/S.kt", star)]);
    run(
        &k,
        &[
            (
                "a Kotlin default type",
                "p/K.kt",
                "fun run",
                None,
                "List",
                Type,
                external("kotlin.collections.List"),
            ),
            (
                "a Kotlin default function is a value, not a type",
                "p/K.kt",
                "fun run",
                None,
                "println",
                Value,
                external("kotlin.io.println"),
            ),
            (
                "a Kotlin default function is not a type",
                "p/K.kt",
                "fun run",
                None,
                "println",
                Type,
                NameVerdict::Unbound,
            ),
            (
                "a java.lang type seen from Kotlin",
                "p/K.kt",
                "fun run",
                None,
                "Thread",
                Type,
                external("java.lang.Thread"),
            ),
            (
                "a java.lang type seen from Java",
                "p/M.java",
                "int run",
                None,
                "String",
                Type,
                external("java.lang.String"),
            ),
            (
                "a name in no table is unbound, never assumed external",
                "p/K.kt",
                "fun run",
                None,
                "NoSuchThing",
                Type,
                NameVerdict::Unbound,
            ),
            (
                "an unindexed star could supply an otherwise unbound name",
                "q/S.kt",
                "fun run",
                None,
                "NoSuchThing",
                Type,
                NameVerdict::MaybeExternal,
            ),
            (
                "base_star: a library star could supply even a default name, so it outranks the default",
                "q/S.kt",
                "fun run",
                None,
                "List",
                Type,
                NameVerdict::MaybeExternal,
            ),
        ],
    );
}

// ------------------------------------------------------------ rank 1

#[test]
fn rank_1_qualified_spellings() {
    let a = "package a.b\n\nclass Outer {\n    class Inner {\n        class Deep\n    }\n    companion object {\n        fun make(): Int = 1\n    }\n}\nobject Util {\n    fun go(): Int = 1\n}\n";
    let user = "package u\n\nimport a.b.Outer\nimport a.b.Util as U\n\nfun run(x: Int): Int = 1\n";
    let k = corpus(&[("a/A.kt", a), ("u/U.kt", user)]);
    let site = Some("u/U.kt::run");
    run(
        &k,
        &[
            (
                "nested types through an imported head",
                "u/U.kt",
                "fun run",
                site,
                "Outer.Inner.Deep",
                Type,
                decl("a/A.kt", "Outer.Inner.Deep"),
            ),
            (
                "a member through an imported head",
                "u/U.kt",
                "fun run",
                site,
                "Outer.make",
                Value,
                decl("a/A.kt", "Outer.make"),
            ),
            (
                "a member through an alias",
                "u/U.kt",
                "fun run",
                site,
                "U.go",
                Value,
                decl("a/A.kt", "Util.go"),
            ),
            (
                "a fully qualified spelling",
                "u/U.kt",
                "fun run",
                site,
                "a.b.Outer.Inner",
                Type,
                decl("a/A.kt", "Outer.Inner"),
            ),
            (
                "a segment the type does not declare",
                "u/U.kt",
                "fun run",
                site,
                "Outer.Missing",
                Type,
                NameVerdict::Unbound,
            ),
            (
                "a spelling nothing in the repo names is external, as an import of it would be",
                "u/U.kt",
                "fun run",
                site,
                "kotlin.collections.List",
                Type,
                external("kotlin.collections.List"),
            ),
            (
                "a local head is a value, not a declaration",
                "u/U.kt",
                "fun run",
                site,
                "x.toString",
                Value,
                NameVerdict::Local,
            ),
        ],
    );
    let ext = "package v\n\nimport ext.Task\n\nfun run(): Int = 1\n";
    let k = corpus(&[("v/V.kt", ext)]);
    let found = k.resolve(
        "v/V.kt",
        "fun run",
        Some("v/V.kt::run"),
        "Task.Nested",
        Type,
    );
    assert_eq!(found, external("ext.Task.Nested"));
}

// ------------------------------------------- the design's probe expectations

/// x1, x2, ChronosFlow: an extension's receiver, resolved at the extension's
/// own declaration site, is the imported external type, whatever repo class of
/// the same name another package declares.
#[test]
fn the_receiver_of_an_extension_on_an_imported_external_type_is_external() {
    let other = "package other\n\nclass Task {\n    fun toItem(): Int = 9\n}\n";
    let widget = "package other\n\nclass Widget {\n    fun toItem(): Int = 9\n}\n";
    let nested = "package w\n\nsealed interface UndoableAction {\n    data class Task(val id: Int) : UndoableAction\n}\n";
    let f = "package f\n\nimport ext.Task\n\nprivate fun Task.toItem(): Int = 1\n\nfun build(t: Task): Int = t.toItem()\n";
    let k = corpus(&[
        ("other/Task.kt", other),
        ("other/Widget.kt", widget),
        ("w/W.kt", nested),
        ("f/F.kt", f),
    ]);
    run(
        &k,
        &[
            (
                "the receiver spelling `Task` at the extension's declaration",
                "f/F.kt",
                "private fun Task.toItem",
                None,
                "Task",
                Type,
                external("ext.Task"),
            ),
            (
                "x3: a parameter's declared type is the external import, not other.Task",
                "f/F.kt",
                "fun build",
                Some("f/F.kt::build"),
                "Task",
                Type,
                external("ext.Task"),
            ),
        ],
    );
    let found = k.resolver.jvm_decls("f.toItem");
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].receiver, Receiver::Last("Task".to_string()));
}

/// z3: the corpus declares `List` twice, in packages `p` neither imports; the
/// receiver of `List<String>.total()` is the default `kotlin.collections.List`
/// (the extension is owned by the same external type, so the edge is true). When
/// `p` star-imports one of them the name is that class instead, and the
/// extension is owned by a different type than the receiver.
#[test]
fn z3_a_name_the_corpus_declares_twice() {
    let q = "package q\n\nclass List<T>\n";
    let r = "package r\n\nclass List<T>\n";
    let plain = "package p\n\nprivate fun List<String>.total(): Int = 1\n\nfun use(): Int = 1\n";
    let starred = "package s\n\nimport q.*\n\nprivate fun List<String>.total(): Int = 1\n\nfun use(): Int = 1\n";
    let k = corpus(&[
        ("q/L.kt", q),
        ("r/L.kt", r),
        ("p/Z.kt", plain),
        ("s/Z.kt", starred),
    ]);
    run(
        &k,
        &[
            (
                "neither declared nor imported: the default import",
                "p/Z.kt",
                "fun use",
                Some("p/Z.kt::use"),
                "List",
                Type,
                external("kotlin.collections.List"),
            ),
            (
                "star-importing one of them: that class, so the extension is not its",
                "s/Z.kt",
                "fun use",
                Some("s/Z.kt::use"),
                "List",
                Type,
                decl("q/L.kt", "List"),
            ),
        ],
    );
}

/// e3: a same-named type in another package does not block this package's
/// top-level function.
#[test]
fn e3_a_same_named_type_in_another_package_does_not_block() {
    let a = "package q\n\nclass Sub {\n    fun make(): Int = 1\n}\n";
    let src = "package p\n\nclass Repo { fun find(): Int = 1 }\n\nfun make(): Repo = Repo()\n\nclass Sub {\n    fun use(): Int {\n        val r = make()\n        return r.find()\n    }\n}\n";
    let k = corpus(&[("q/Sub.kt", a), ("p/Z.kt", src)]);
    let found = k.resolve(
        "p/Z.kt",
        "val r = make()",
        Some("p/Z.kt::Sub.use"),
        "make",
        Value,
    );
    assert_eq!(found, decl("p/Z.kt", "make"));
}

/// Scala answers `Unmodelled` until V1 gives it a package fact, and so does a
/// file with no package header: the legacy ladder keeps those.
#[test]
fn scala_and_headerless_files_are_unmodelled() {
    let scala = "package a\n\nclass Task {\n  def find(): Int = 1\n}\n";
    let bare = "class Bare {\n    fun f() {}\n}\n";
    let k = corpus(&[("a/Task.scala", scala), ("Bare.kt", bare)]);
    run(
        &k,
        &[
            (
                "r4: Scala",
                "a/Task.scala",
                "class Task",
                None,
                "Task",
                Type,
                NameVerdict::Unmodelled,
            ),
            (
                "a headerless Kotlin file",
                "Bare.kt",
                "class Bare",
                None,
                "Bare",
                Type,
                NameVerdict::Unmodelled,
            ),
        ],
    );
    let swift = corpus(&[("A.swift", "struct Node {}\n")]);
    assert_eq!(
        swift.resolver.resolve_name(
            &NameSite {
                file: "A.swift",
                language: "swift",
                enclosing: None,
                byte_offset: 0,
                call: false
            },
            "Node",
            Type
        ),
        NameVerdict::Unmodelled
    );
}

// ------------------------------------------------- labels are not verdicts

/// A member of a labelled owner binds as a declaration; a label never turns a
/// verdict into `Ambiguous`.
#[test]
fn a_ledger_label_never_changes_a_verdict() {
    let src = "package p\n\nclass Outer {\n    fun ok(): Int = 1\n    fun a(): Int {\n        class Broken {\n            fun x( {\n        }\n        return 1\n    }\n    fun b(): Int = 1\n}\n";
    let k = corpus(&[("p/A.kt", src)]);
    let labelled = k.resolver.jvm_decls("p.Outer.b");
    assert_eq!(labelled.len(), 1);
    assert!(labelled[0].ledger_label().is_some(), "the row is labelled");
    for name in ["ok", "b"] {
        let found = k.resolve("p/A.kt", "return 1", Some("p/A.kt::Outer.a"), name, Value);
        assert_eq!(found, decl("p/A.kt", &format!("Outer.{name}")), "{name}");
    }
}

// --------------------------------------------------------------- the memo

#[test]
fn verdicts_are_memoised_on_file_scope_name_and_namespace() {
    let src = "package p\n\nclass C {\n    fun make(): Int = 1\n    fun a(): Int = make()\n    fun b(): Int = make()\n}\n";
    let k = corpus(&[("p/C.kt", src)]);
    let first = k.resolve(
        "p/C.kt",
        "make()\n    fun b",
        Some("p/C.kt::C.a"),
        "make",
        Value,
    );
    let after_first = k.resolver.name_memo.lock().expect("memo").len();
    let second = k.resolve("p/C.kt", "make()\n}", Some("p/C.kt::C.b"), "make", Value);
    let after_second = k.resolver.name_memo.lock().expect("memo").len();
    assert_eq!(first, decl("p/C.kt", "C.make"));
    assert_eq!(first, second);
    assert!(after_first >= 1);
    assert_eq!(
        after_first, after_second,
        "a second site in the same scope is a memo hit"
    );
    let other_namespace = k.resolve("p/C.kt", "make()\n}", Some("p/C.kt::C.b"), "make", Type);
    assert_eq!(other_namespace, NameVerdict::Unbound);
    assert!(k.resolver.name_memo.lock().expect("memo").len() > after_second);

    // A new index starts from an empty memo.
    let mut resolver = Resolver::new();
    let extractions = vec![extract_file("p/C.kt", src)];
    resolver.index_extractions(&extractions);
    resolver.index_extractions(&extractions);
    assert!(resolver.name_memo.lock().expect("memo").is_empty());
}

// ---------------------------------------------- imports, defaults, allow-list

#[test]
fn import_statements_are_parsed_from_their_source_text() {
    use super::jvm_imports::{parse_jvm_import, ParsedImport};
    let parsed = |raw: &str| parse_jvm_import(raw);
    let import = |path: &str, star: bool, is_static: bool, alias: Option<&str>| {
        Some(ParsedImport {
            path: path.to_string(),
            star,
            is_static,
            alias: alias.map(str::to_string),
        })
    };
    assert_eq!(parsed("import a.b.C"), import("a.b.C", false, false, None));
    assert_eq!(
        parsed("import a.b.C as D"),
        import("a.b.C", false, false, Some("D"))
    );
    assert_eq!(parsed("import a.b.*"), import("a.b", true, false, None));
    assert_eq!(parsed("import a.b.C;"), import("a.b.C", false, false, None));
    assert_eq!(
        parsed("import static a.B.c;"),
        import("a.B.c", false, true, None)
    );
    assert_eq!(
        parsed("import static a.B.*;"),
        import("a.B", true, true, None)
    );
    assert_eq!(parsed("import a.b.*;"), import("a.b", true, false, None));
    assert_eq!(
        parsed("  import   a.b.C  "),
        import("a.b.C", false, false, None)
    );
    for bad in [
        "",
        "import",
        "importa.b",
        "import ",
        "import a..b",
        "import a.b.* as X",
        "package a.b",
    ] {
        assert_eq!(parsed(bad), None, "{bad:?}");
    }
}

#[test]
fn default_import_tables() {
    use crate::builtins::default_import;
    assert_eq!(
        default_import("kotlin", "List", true).as_deref(),
        Some("kotlin.collections.List")
    );
    assert_eq!(
        default_import("kotlin", "println", false).as_deref(),
        Some("kotlin.io.println")
    );
    assert_eq!(default_import("kotlin", "println", true), None);
    assert_eq!(
        default_import("kotlin", "Thread", true).as_deref(),
        Some("java.lang.Thread")
    );
    assert_eq!(
        default_import("kotlin", "JvmStatic", true).as_deref(),
        Some("kotlin.jvm.JvmStatic")
    );
    assert_eq!(
        default_import("java", "String", true).as_deref(),
        Some("java.lang.String")
    );
    assert_eq!(default_import("java", "List", true), None);
    assert_eq!(default_import("scala", "List", true), None);
    assert_eq!(default_import("kotlin", "NoSuchThing", false), None);
}

/// e7: the declared type is resolved by the explicit import, and the static
/// import names the factory as a member of `U`, not a type.
#[test]
fn e7_a_declared_type_and_a_static_import_factory() {
    let a = "package p;\n\npublic class Repo { public int find() { return 1; } }\n";
    let u =
        "package p;\n\npublic class U {\n    public static Repo make() { return new Repo(); }\n}\n";
    let m = "package q;\n\nimport p.Repo;\nimport static p.U.make;\n\npublic class M {\n    int use() {\n        Repo r = make();\n        return r.find();\n    }\n}\n";
    let k = corpus(&[("p/Repo.java", a), ("p/U.java", u), ("q/M.java", m)]);
    let site = Some("q/M.java::M.use");
    run(
        &k,
        &[
            (
                "the declared type `Repo r`",
                "q/M.java",
                "Repo r = make()",
                site,
                "Repo",
                Type,
                decl("p/Repo.java", "Repo"),
            ),
            (
                "the factory `make()` is U's static member",
                "q/M.java",
                "Repo r = make()",
                site,
                "make",
                Value,
                decl("p/U.java", "U.make"),
            ),
            (
                "and `make` names no type",
                "q/M.java",
                "Repo r = make()",
                site,
                "make",
                Type,
                NameVerdict::Unbound,
            ),
        ],
    );
}

/// s6 and `base_star_import_after_explicit_nominal`: an explicit external import
/// beats a star of the repo package, in either source order.
#[test]
fn s6_an_explicit_external_import_beats_a_star_in_either_order() {
    let a = "package a\n\nclass Repo {\n    fun find(): Int = 1\n}\n";
    let before = "package c\n\nimport ext.Repo\nimport a.*\n\nfun run(r: Repo): Int = 1\n";
    let after = "package c\n\nimport a.*\nimport ext.Repo\n\nfun run2(r: Repo): Int = 1\n";
    let k = corpus(&[("a/A.kt", a), ("c/B.kt", before), ("c/A.kt", after)]);
    run(
        &k,
        &[
            (
                "the explicit import first",
                "c/B.kt",
                "fun run",
                Some("c/B.kt::run"),
                "Repo",
                Type,
                external("ext.Repo"),
            ),
            (
                "the explicit import last",
                "c/A.kt",
                "fun run2",
                Some("c/A.kt::run2"),
                "Repo",
                Type,
                external("ext.Repo"),
            ),
        ],
    );
}

/// `z3_same_file_local_class_list_recall`: a class the package declares beats
/// the default import of the same name.
#[test]
fn z3_a_same_package_class_beats_the_default_import() {
    let src = "package p\n\nclass List<T>\n\nprivate fun List<String>.total(): Int = 1\n\nfun use(): Int = 1\n";
    let k = corpus(&[("p/Z.kt", src)]);
    let found = k.resolve("p/Z.kt", "fun use", Some("p/Z.kt::use"), "List", Type);
    assert_eq!(found, decl("p/Z.kt", "List"));
}

#[test]
fn the_stem_rung_is_allowed_for_c_family_and_erlang_only() {
    use crate::importpath::stem_rung_allowed;
    for allowed in ["c", "cpp", "objc", "cuda", "erlang"] {
        assert!(stem_rung_allowed(allowed), "{allowed} should be allowed");
    }
    for disallowed in [
        "java", "kotlin", "scala", "dart", "php", "ruby", "lua", "luau", "r", "nix", "pascal",
        "solidity", "cfml", "go", "python", "rust", "swift",
    ] {
        assert!(
            !stem_rung_allowed(disallowed),
            "{disallowed} should not allow basename fallback"
        );
    }
}

#[test]
fn basename_fallback_and_disallowed_external_imports_never_populate_file_bindings() {
    use crate::resolver::Resolver;
    use devmap_extract::extract_file;

    // 1. External Kotlin and PHP imports must not populate import_bindings.
    let ext_files = [
        (
            "src/main/kotlin/app/App.kt",
            "package app\n\nimport ext.Repo\n\nfun run() {}\n",
        ),
        ("unrelated/Repo.kt", "package other\n\nclass Repo\n"),
        (
            "src/App.php",
            "<?php\nnamespace App;\n\nuse Ext\\Repo;\nclass App {}\n",
        ),
        (
            "unrelated/Repo.php",
            "<?php\nnamespace Other;\nclass Repo {}\n",
        ),
    ];
    let extractions: Vec<_> = ext_files
        .iter()
        .map(|(path, src)| extract_file(path, src))
        .collect();
    let mut resolver = Resolver::new();
    resolver.index_extractions(&extractions);
    assert!(
        resolver
            .import_bindings
            .get("src/main/kotlin/app/App.kt")
            .is_none_or(|b| b.is_empty()),
        "Kotlin external import must not populate import_bindings: {:?}",
        resolver.import_bindings.get("src/main/kotlin/app/App.kt")
    );
    assert!(
        resolver
            .import_bindings
            .get("src/App.php")
            .is_none_or(|b| b.is_empty()),
        "PHP external import must not populate import_bindings: {:?}",
        resolver.import_bindings.get("src/App.php")
    );

    // 2. C++ and Erlang basename-fallback includes must not populate
    // deterministic import_bindings or cstyle_included_files.
    let fallback_files = [
        ("app/main.cpp", "#include \"widget.hpp\"\nvoid run() {}\n"),
        ("vendor/unconfigured/widget.hpp", "class Widget {};\n"),
        (
            "src/app.erl",
            "-module(app).\n-include_lib(\"mydep/include/records.hrl\").\nrun() -> ok.\n",
        ),
        ("deps/mydep/priv_headers/records.hrl", "-record(r, {a}).\n"),
    ];
    let extractions: Vec<_> = fallback_files
        .iter()
        .map(|(path, src)| extract_file(path, src))
        .collect();
    let mut resolver = Resolver::new();
    resolver.index_extractions(&extractions);
    assert!(
        resolver
            .import_bindings
            .get("app/main.cpp")
            .is_none_or(|b| b.is_empty()),
        "C++ basename fallback must not populate deterministic import_bindings"
    );
    assert!(
        resolver
            .cstyle_included_files
            .get("app/main.cpp")
            .is_none_or(|s| s.is_empty()),
        "C++ basename fallback must not populate deterministic cstyle_included_files"
    );
    assert!(
        resolver
            .import_bindings
            .get("src/app.erl")
            .is_none_or(|b| b.is_empty()),
        "Erlang basename fallback must not populate deterministic import_bindings"
    );
}
