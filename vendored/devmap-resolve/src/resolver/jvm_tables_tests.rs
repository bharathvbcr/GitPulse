//! The JVM declaration tables (`jvm_tables.rs`) and the `resolve_name` seam.
//!
//! The governing rule under test: a table never asserts an owner or an FQN it
//! cannot be sure of. A case the facts cannot decide is asserted to be
//! `Uncertain`, never to be a confident answer.

use super::*;
#[cfg(feature = "parse")]
use devmap_extract::extract_file;

/// Every row of both tables, for the probe files that only look.
#[allow(dead_code)]
pub(super) fn print_tables(resolver: &Resolver) {
    for (fqn, rows) in &resolver.jvm_decl_by_fqn {
        for row in rows.iter() {
            let d = &resolver.jvm_decl_rows[row];
            eprintln!(
                "  DECL {fqn} -> {:?} id={} sym={} top={:?} cont={:?} rcv={:?} {:?} x{}",
                d.kind,
                d.id.path,
                d.symbol,
                d.top_level(),
                d.container,
                d.receiver,
                d.placement,
                d.copies
            );
        }
    }
    for ((owner, name), rows) in &resolver.jvm_members {
        let owner = &resolver.jvm_decl_rows[*owner].id;
        let ids: Vec<&str> = rows
            .iter()
            .map(|row| &*resolver.jvm_decl_rows[row].id.path)
            .collect();
        eprintln!("  MEM {}::{} . {name} -> {ids:?}", owner.file, owner.path);
    }
}

#[cfg(feature = "parse")]
fn indexed(files: &[(&str, &str)]) -> Resolver {
    let extractions: Vec<_> = files
        .iter()
        .map(|(path, source)| extract_file(path, source))
        .collect();
    let mut resolver = Resolver::new();
    resolver.index_extractions(&extractions);
    resolver
}

#[cfg(feature = "parse")]
fn only<'a>(resolver: &'a Resolver, fqn: &str) -> &'a JvmDecl {
    let found = resolver.jvm_decls(fqn);
    assert_eq!(found.len(), 1, "{fqn}: {found:?}");
    found[0]
}

#[cfg(feature = "parse")]
fn owner_of(resolver: &Resolver, fqn: &str) -> Owner {
    Owner::Decl(only(resolver, fqn).id.clone())
}

#[cfg(feature = "parse")]
fn certain(decl: &JvmDecl) {
    assert_eq!(decl.placement, Placement::Certain, "{decl:?}");
}

// ---------------------------------------------------------------- identity

/// `Outer.A.Inner` and `Outer.B.Inner` are different declarations, and neither
/// answers the bare `a.Inner`: the container chain is part of the key.
#[test]
#[cfg(feature = "parse")]
fn a_nested_type_is_keyed_by_its_container_chain() {
    let source = "package a\n\nclass Outer {\n    class A {\n        class Inner\n    }\n    class B {\n        class Inner\n    }\n}\n";
    let resolver = indexed(&[("a/Outer.kt", source)]);

    let a = only(&resolver, "a.Outer.A.Inner");
    let b = only(&resolver, "a.Outer.B.Inner");
    assert_ne!(a.id, b.id);
    assert_eq!(a.container_segments(), ["Outer", "A"]);
    assert_eq!(b.container_segments(), ["Outer", "B"]);
    assert_eq!(a.top_level(), Some(false));
    assert_eq!(b.top_level(), Some(false));
    assert!(resolver.jvm_decls("a.Inner").is_empty());
    assert!(resolver.jvm_decls("a.Outer.Inner").is_empty());
    assert_eq!(only(&resolver, "a.Outer").top_level(), Some(true));
}

/// The extractor's qualified name keeps only the direct parent, so
/// `X.A.Inner.f` and `Y.A.Inner.f` are both `Inner.f`. The ids here are not.
#[test]
#[cfg(feature = "parse")]
fn two_chains_with_one_extractor_id_are_distinct_owners_with_separate_members() {
    let source = "package p\n\nclass X {\n    class A {\n        class Inner {\n            fun f(): Int = 1\n        }\n    }\n}\nclass Y {\n    class A {\n        class Inner {\n            fun g(): Int = 2\n            fun f(): Int = 3\n        }\n    }\n}\n";
    let resolver = indexed(&[("p/A.kt", source)]);

    let x = only(&resolver, "p.X.A.Inner");
    let y = only(&resolver, "p.Y.A.Inner");
    assert_ne!(x.id, y.id);
    assert_eq!(x.symbol, y.symbol, "the extractor cannot tell them apart");

    let owner_x = Owner::Decl(x.id.clone());
    let owner_y = Owner::Decl(y.id.clone());
    let f_x = resolver.jvm_members(&owner_x, "f");
    let f_y = resolver.jvm_members(&owner_y, "f");
    assert_eq!(f_x.len(), 1);
    assert_eq!(f_y.len(), 1);
    assert_eq!(&*f_x[0].id.path, "X.A.Inner.f");
    assert_eq!(&*f_y[0].id.path, "Y.A.Inner.f");
    assert!(resolver.jvm_members(&owner_x, "g").is_empty());
    assert_eq!(resolver.jvm_members(&owner_y, "g").len(), 1);
    assert_eq!(
        resolver.jvm_decl(&f_x[0].id).map(|d| &d.id),
        Some(&f_x[0].id)
    );
}

/// A top-level `a.Repo` and a nested `a.Outer.Repo` share the simple name
/// `jvm_package_symbols` keys on; here they are two rows under two names.
#[test]
#[cfg(feature = "parse")]
fn a_nested_type_never_answers_a_top_level_spelling() {
    let top = "package a\n\nclass Repo\n";
    let nested = "package a\n\nclass Outer {\n    class Repo\n}\n";
    let resolver = indexed(&[("a/Repo.kt", top), ("a/Outer.kt", nested)]);

    let repo = only(&resolver, "a.Repo");
    assert_eq!(repo.top_level(), Some(true));
    assert_eq!(&*repo.id.file, "a/Repo.kt");
    let inner = only(&resolver, "a.Outer.Repo");
    assert_eq!(inner.top_level(), Some(false));
    assert_eq!(&*inner.id.file, "a/Outer.kt");
}

/// Members are owned by the declaration, not the bare type name: two classes
/// both called `Repo` keep separate `find` rows.
#[test]
#[cfg(feature = "parse")]
fn members_are_keyed_by_the_owning_declaration() {
    let a = "package a\n\nclass Repo {\n    fun find(): Int = 1\n}\n";
    let b = "package b\n\nclass Repo {\n    fun find(): Int = 2\n}\n";
    let resolver = indexed(&[("a/Repo.kt", a), ("b/Repo.kt", b)]);

    let owner_a = owner_of(&resolver, "a.Repo");
    let owner_b = owner_of(&resolver, "b.Repo");
    let from_a = resolver.jvm_members(&owner_a, "find");
    let from_b = resolver.jvm_members(&owner_b, "find");
    assert_eq!(from_a.len(), 1);
    assert_eq!(from_b.len(), 1);
    assert_eq!(&*from_a[0].id.file, "a/Repo.kt");
    assert_eq!(&*from_b[0].id.file, "b/Repo.kt");
    assert!(resolver.jvm_members(&owner_a, "missing").is_empty());
    assert!(resolver
        .jvm_members(&Owner::External("a.Repo".to_string()), "find")
        .is_empty());
}

/// A companion's members belong to the enclosing class, and an enum entry
/// to its enum.
#[test]
#[cfg(feature = "parse")]
fn companion_members_and_enum_entries_belong_to_the_enclosing_type() {
    let source = "package p\n\nclass Host {\n    companion object {\n        fun make(): Int = 1\n    }\n}\n\nenum class Mode { FAST, SLOW }\n";
    let resolver = indexed(&[("p/Z.kt", source)]);

    assert_eq!(
        resolver
            .jvm_members(&owner_of(&resolver, "p.Host"), "make")
            .len(),
        1
    );
    assert_eq!(
        resolver
            .jvm_members(&owner_of(&resolver, "p.Mode"), "FAST")
            .len(),
        1
    );
    assert_eq!(
        only(&resolver, "p.Host.make").container_segments(),
        ["Host"]
    );
}

/// A function or class declared inside a callable is local to it: it is in
/// neither table, so no spelling from outside can reach it.
#[test]
#[cfg(feature = "parse")]
fn a_declaration_local_to_a_callable_is_in_no_table() {
    let source = "package p\n\nclass C {\n    fun run(): Int {\n        fun helper(): Int = 1\n        class Scratch {\n            fun inner(): Int = 2\n        }\n        return helper()\n    }\n}\n";
    let resolver = indexed(&[("p/C.kt", source)]);

    for fqn in [
        "p.helper",
        "p.C.helper",
        "p.Scratch",
        "p.C.Scratch",
        "p.C.Scratch.inner",
    ] {
        assert!(resolver.jvm_decls(fqn).is_empty(), "{fqn}");
    }
    let owner = owner_of(&resolver, "p.C");
    assert!(resolver.jvm_members(&owner, "helper").is_empty());
    assert_eq!(resolver.jvm_members(&owner, "run").len(), 1);
}

/// Java files feed the same tables, so a Java caller can reach a Kotlin
/// declaration by qualified name.
#[test]
#[cfg(feature = "parse")]
fn java_and_kotlin_declarations_share_the_fqn_table() {
    let java = "package p;\n\npublic class U {\n    public static int make() { return 1; }\n}\n";
    let kotlin = "package p\n\nclass Foo {\n    fun go(): Int = 1\n}\n";
    let resolver = indexed(&[("p/U.java", java), ("p/Foo.kt", kotlin)]);

    assert_eq!(only(&resolver, "p.U.make").container_segments(), ["U"]);
    assert_eq!(only(&resolver, "p.U.make").receiver, Receiver::NotExtension);
    assert_eq!(only(&resolver, "p.Foo").top_level(), Some(true));
    assert_eq!(
        resolver
            .jvm_members(&owner_of(&resolver, "p.Foo"), "go")
            .len(),
        1
    );
}

/// A file with no package header has no rows, and re-indexing starts from
/// empty tables.
#[test]
#[cfg(feature = "parse")]
fn a_reindex_replaces_the_tables_and_a_headerless_file_has_no_rows() {
    let mut resolver = Resolver::new();
    let first = vec![extract_file("a/Repo.kt", "package a\n\nclass Repo\n")];
    resolver.index_extractions(&first);
    assert_eq!(resolver.jvm_decls("a.Repo").len(), 1);

    let second = vec![extract_file(
        "b/Bare.kt",
        "class Bare {\n    fun f() {}\n}\n",
    )];
    resolver.index_extractions(&second);
    assert!(resolver.jvm_decls("a.Repo").is_empty());
    assert!(resolver.jvm_decls(".Bare").is_empty());
    assert!(resolver.jvm_decl_rows.is_empty() && resolver.jvm_decl_index.is_empty());
}

/// A package is never empty or dotted at an end, so an FQN cannot start with
/// a dot.
#[test]
fn a_package_cannot_be_empty_or_malformed() {
    for bad in ["", ".", ".a", "a.", "a..b", "a b", " "] {
        assert!(Package::new(bad).is_none(), "{bad:?}");
    }
    assert_eq!(
        Package::new("a.b").map(|p| p.as_str().to_string()),
        Some("a.b".to_string())
    );
}

// ------------------------------------------------------------------- twins

/// Identical declarations in one file (a duplicated class, `expect`/`actual`)
/// are one declaration with a copy count, not several rows of one id.
#[test]
#[cfg(feature = "parse")]
fn identical_declarations_in_one_file_are_one_row_with_a_copy_count() {
    let source = "package same\nclass Tw {\n    fun a(): Int = 1\n}\nclass Tw {\n    fun a(): Int = 2\n}\nexpect class Ex {\n    fun f(): Int\n}\nactual class Ex {\n    actual fun f(): Int = 1\n}\n";
    let resolver = indexed(&[("z/Cfg.kt", source)]);

    let tw = only(&resolver, "same.Tw");
    assert_eq!(tw.copies, 2);
    certain(tw);
    let members = resolver.jvm_members(&owner_of(&resolver, "same.Tw"), "a");
    assert_eq!(members.len(), 1, "{members:?}");
    assert_eq!(members[0].copies, 2);
    assert_eq!(only(&resolver, "same.Ex").copies, 2);
}

/// The same name in two files is two declarations, not twins.
#[test]
#[cfg(feature = "parse")]
fn the_same_name_in_two_files_is_two_declarations() {
    let one = "package same\nclass Dup { fun f() {} }\n";
    let resolver = indexed(&[("x/One.kt", one), ("y/Two.kt", one)]);

    let rows = resolver.jvm_decls("same.Dup");
    assert_eq!(rows.len(), 2);
    assert_ne!(rows[0].id, rows[1].id);
    assert!(rows.iter().all(|row| row.copies == 1));
}

// -------------------------------------------------- extension receivers

/// The extractor keeps the last segment of a receiver and drops a nullable or
/// function-type receiver entirely: only what is visible is asserted.
#[test]
#[cfg(feature = "parse")]
fn extension_receivers_are_kept_as_seen_and_unseen_is_not_plain() {
    let source = "package p\n\nimport ext.Task\n\nfun List<String>.total(): Int = 1\nfun Task?.orNull(): Int = 1\nfun ext.Task.qualified(): Int = 1\nfun Outer.Inner.deep(): Int = 1\nval Task.prop: Int get() = 1\nfun (() -> Unit).fn(): Int = 1\nclass C {\n    fun Task.memberExt(): Int = 1\n    fun plain(): Int = 1\n}\nfun plainTop(): Int = 1\n";
    let resolver = indexed(&[("p/E.kt", source)]);

    let last = |fqn: &str| only(&resolver, fqn).receiver.clone();
    assert_eq!(last("p.total"), Receiver::Last("List".to_string()));
    assert_eq!(last("p.qualified"), Receiver::Last("Task".to_string()));
    assert_eq!(last("p.deep"), Receiver::Last("Inner".to_string()));
    assert_eq!(last("p.prop"), Receiver::Last("Task".to_string()));
    // No marker survives a nullable or function-type receiver, and none
    // exists for a plain function: these cannot be told apart.
    assert_eq!(last("p.orNull"), Receiver::Unseen);
    assert_eq!(last("p.fn"), Receiver::Unseen);
    assert_eq!(last("p.plainTop"), Receiver::Unseen);

    // A member extension keeps both receivers: it is a member of `C` (the
    // dispatch receiver) and carries the extension receiver `Task`.
    let member_ext = only(&resolver, "p.C.memberExt");
    assert_eq!(member_ext.receiver, Receiver::Last("Task".to_string()));
    assert_eq!(member_ext.container_segments(), ["C"]);
    assert_eq!(&*member_ext.id.path, "C.<Task>.memberExt");
    assert_eq!(only(&resolver, "p.C.plain").receiver, Receiver::Unseen);
}

/// Two extensions of one name on different receivers are different
/// declarations.
#[test]
#[cfg(feature = "parse")]
fn extensions_of_one_name_on_different_receivers_have_distinct_ids() {
    let source = "package p\n\nfun A.f(): Int = 1\nfun B.f(): Int = 2\n";
    let resolver = indexed(&[("p/F.kt", source)]);

    let rows = resolver.jvm_decls("p.f");
    assert_eq!(rows.len(), 2);
    assert_ne!(rows[0].id, rows[1].id);
}

// ----------------------------------------------- anonymous and local bodies

/// V8, characterized: a Java anonymous class in a field initializer has no
/// symbol of its own, so its method is taken for a member of the enclosing class
/// and no label is set. Pinned as a visible gap until extract-v98 emits it (the
/// matching ignored probe is
/// `v8_a_java_anonymous_class_method_is_not_a_member_of_its_host`).
#[test]
#[cfg(feature = "parse")]
fn a_java_anonymous_class_body_is_taken_for_a_member_until_v8() {
    let source = "package p;\n\npublic class J {\n    Object o = new Object() {\n        public int anon() { return 1; }\n    };\n    int real() { return 1; }\n}\n";
    let resolver = indexed(&[("p/B.java", source)]);

    let owner = owner_of(&resolver, "p.J");
    let anon = resolver.jvm_members(&owner, "anon");
    assert_eq!(anon.len(), 1, "taken for a member today (V8)");
    assert_eq!(anon[0].ledger_label(), None);
    assert_eq!(only(&resolver, "p.J.real").ledger_label(), None);
}

/// V7, characterized: a Kotlin object expression in a property initializer
/// leaves no fact, so its member is taken for a member of the class and no
/// label is set. This is the pre-existing mis-ownership (`kg.V7`), pinned so
/// it is a visible gap until the extractor emits property symbols, not a
/// guess dressed as a label.
#[test]
#[cfg(feature = "parse")]
fn a_kotlin_object_expression_is_taken_for_a_member_until_v7() {
    let source = "package p\n\nclass C {\n    private val o = object {\n        fun anon(): Int = 1\n    }\n    fun real(): Int = 2\n}\n";
    let resolver = indexed(&[("p/C.kt", source)]);

    let owner = owner_of(&resolver, "p.C");
    let anon = resolver.jvm_members(&owner, "anon");
    assert_eq!(anon.len(), 1, "taken for a member today (V7)");
    assert_eq!(anon[0].ledger_label(), None);
    assert_eq!(only(&resolver, "p.C.real").ledger_label(), None);
}

/// A supertype constructor call and a `by lazy` are no evidence of an object
/// expression: they set no label.
#[test]
#[cfg(feature = "parse")]
fn a_supertype_constructor_call_and_by_lazy_set_no_label() {
    let source = "package p\n\nopen class Base(val n: Int)\n\nclass C(val x: Int) : Base(1) {\n    val lazyValue: Int by lazy { compute() }\n    val typed: Int = compute()\n    fun real(): Int = 1\n}\nfun compute(): Int = 1\n";
    let resolver = indexed(&[("p/C.kt", source)]);

    assert_eq!(only(&resolver, "p.C").ledger_label(), None);
    assert_eq!(only(&resolver, "p.C.real").ledger_label(), None);
}

/// A label is inherited down the chain: the chain above a member is only as
/// good as its owner's. `ok` ends before the error but sits in a class that
/// contains it.
#[test]
#[cfg(feature = "parse")]
fn a_label_is_inherited_by_nested_declarations() {
    let source = "package p\n\nclass Outer {\n    fun ok(): Int = 1\n    fun a(): Int {\n        class Broken {\n            fun x( {\n        }\n        return 1\n    }\n    fun b(): Int = 1\n}\n";
    let resolver = indexed(&[("p/A.kt", source)]);

    let ok = only(&resolver, "p.Outer.ok");
    assert_eq!(ok.ledger_label(), Some(Doubt::PartialParse));
    assert_eq!(ok.top_level(), None);
}

/// A label is a ledger note only: a labelled row is returned from both tables
/// exactly like an unlabelled one, in the same list, never filtered or ranked.
#[test]
#[cfg(feature = "parse")]
fn a_labelled_row_is_returned_like_any_other() {
    let source = "package p\n\nclass Outer {\n    fun ok(): Int = 1\n    fun a(): Int {\n        class Broken {\n            fun x( {\n        }\n        return 1\n    }\n    fun b(): Int = 1\n}\n";
    let resolver = indexed(&[("p/A.kt", source)]);

    let owner = owner_of(&resolver, "p.Outer");
    let members_ok = resolver.jvm_members(&owner, "ok");
    assert_eq!(members_ok.len(), 1);
    assert_eq!(members_ok[0].ledger_label(), Some(Doubt::PartialParse));
    assert_eq!(resolver.jvm_decls("p.Outer.ok").len(), 1);
    assert_eq!(resolver.jvm_members(&owner, "b").len(), 1);
}

// ----------------------------------------------------------- parse outcome

/// A symbol after the first parse error may have a wrong chain; one before it
/// is intact. Nothing in a partial file is reported as certainly top-level
/// past the error, and the package is marked as one that may hold unseen names.
#[test]
#[cfg(feature = "parse")]
fn symbols_at_or_after_a_parse_error_are_uncertain_and_never_top_level() {
    let source = "package p\n\nclass Before {\n    fun ok(): Int = 1\n}\nclass Outer {\n    fun a(): Int {\n        class Broken {\n            fun x( {\n        }\n        return 1\n    }\n    fun b(): Int = 1\n}\nclass After {\n    fun c(): Int = 1\n}\n";
    let resolver = indexed(&[("p/A.kt", source)]);

    certain(only(&resolver, "p.Before"));
    certain(only(&resolver, "p.Before.ok"));
    let package = Package::new("p").expect("valid");
    assert!(resolver.jvm_package_is_unsure(&package));
    for row in resolver
        .jvm_decl_rows
        .iter()
        .filter(|d| d.placement != Placement::Certain)
    {
        assert_eq!(row.top_level(), None, "{row:?}");
    }
    assert!(resolver
        .jvm_decl_rows
        .iter()
        .any(|d| d.placement == Placement::Uncertain(Doubt::PartialParse)));
}

/// A Kotlin class with a non-ASCII name is lost by the grammar and its
/// members surface as top-level functions; the file is partial, so they are
/// uncertain rather than top-level.
#[test]
#[cfg(feature = "parse")]
fn a_class_the_grammar_loses_leaves_its_members_uncertain() {
    let source = "package p\n\nclass 日本 {\n    fun h(): Int = 1\n}\nclass After {\n    fun a(): Int = 1\n}\n";
    let resolver = indexed(&[("p/Cjk.kt", source)]);

    for row in resolver
        .jvm_decl_rows
        .iter()
        .filter(|d| d.id.path.ends_with('h'))
    {
        assert_eq!(row.top_level(), None, "{row:?}");
        assert!(matches!(row.placement, Placement::Uncertain(_)));
    }
    assert!(resolver.jvm_package_is_unsure(&Package::new("p").expect("valid")));
}

/// A clean package is not unsure.
#[test]
#[cfg(feature = "parse")]
fn a_cleanly_parsed_package_is_not_unsure() {
    let resolver = indexed(&[("a/Repo.kt", "package a\n\nclass Repo\n")]);
    assert!(!resolver.jvm_package_is_unsure(&Package::new("a").expect("valid")));
}

// ---------------------------------------------------------- the seam

/// Outside Kotlin and Java (ranks in `jvm_names_tests`), every family answers
/// `Unmodelled`, which is the caller's instruction to keep its legacy path.
#[test]
#[cfg(feature = "parse")]
fn resolve_name_is_unmodelled_outside_the_jvm_family() {
    let resolver = indexed(&[("a/Repo.kt", "package a\n\nclass Repo\n")]);
    for language in ["scala", "python", "rust", "swift"] {
        for namespace in [Namespace::Type, Namespace::Value] {
            let site = NameSite {
                file: "a/Repo.kt",
                language,
                enclosing: None,
                byte_offset: 0,
                call: false,
            };
            assert_eq!(
                resolver.resolve_name(&site, "Repo", namespace),
                NameVerdict::Unmodelled,
                "{language} {namespace:?}"
            );
        }
    }
}
