use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use super::*;
use crate::treesitter::{grammar_for, GRAMMAR_LANGUAGE_KEYS};

fn parsed(lang: &str, source: &str) -> Tree {
    let (_, language) = grammar_for(lang).expect("a linked grammar");
    let mut parser = tree_sitter::Parser::new();
    parser.set_language(&language).expect("the grammar loads");
    Tree::new(parser.parse(source, None).expect("a tree"))
}

/// Ask both representations everything the crate asks, of every node.
///
/// Returns how many nodes were compared and how often the flat form answered a
/// field question through the native tree.
fn assert_same_answers(label: &str, tree: &Tree) -> (usize, usize) {
    let language = tree.native.language();
    let mut natives = Vec::new();
    let mut cursor = tree.native.walk();
    'walk: loop {
        natives.push((
            cursor.node(),
            cursor.field_name(),
            tree.records
                .get(natives.len())
                .map_or(0, |record| record.parent),
        ));
        if cursor.goto_first_child() {
            continue;
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                break 'walk;
            }
        }
    }
    assert_eq!(natives.len(), tree.records.len(), "{label}: node count");
    let by_id: HashMap<usize, u32> = natives
        .iter()
        .enumerate()
        .map(|(index, (node, ..))| (node.id(), index as u32))
        .collect();
    let index = |node: Option<tree_sitter::Node>| node.map(|node| by_id[&node.id()]);
    let flat_index = |node: Option<Node>| node.map(|node| node.index);
    let fields: Vec<&str> = (1..=language.field_count() as u16)
        .filter_map(|id| language.field_name_for_id(id))
        .collect();
    let mut through_native = 0;
    let mut native_cursor = tree.native.walk();
    for (at, (native, field, _)) in natives.iter().enumerate() {
        let flat = Node {
            tree,
            index: at as u32,
        };
        let here = format!("{label}: {} {:?}", native.kind(), native.byte_range());
        assert_eq!(flat.kind(), native.kind(), "{here}");
        assert_eq!(flat.kind_id(), native.kind_id(), "{here}");
        assert_eq!(flat.byte_range(), native.byte_range(), "{here}");
        assert_eq!(
            (flat.is_named(), flat.is_extra(), flat.is_missing()),
            (native.is_named(), native.is_extra(), native.is_missing()),
            "{here}"
        );
        assert_eq!(
            (flat.is_error(), flat.has_error()),
            (native.is_error(), native.has_error()),
            "{here}"
        );
        assert_eq!(flat.field_name(), *field, "{here}: field");
        assert_eq!(flat.child_count(), native.child_count(), "{here}");
        assert_eq!(
            flat.named_child_count(),
            native.named_child_count(),
            "{here}"
        );
        assert_eq!(
            flat.descendant_count(),
            native.descendant_count(),
            "{here}: descendants"
        );
        assert_eq!(flat_index(flat.parent()), index(native.parent()), "{here}");
        assert_eq!(
            flat_index(flat.prev_sibling()),
            index(native.prev_sibling()),
            "{here}: previous sibling"
        );
        assert_eq!(
            flat_index(flat.prev_named_sibling()),
            index(native.prev_named_sibling()),
            "{here}: previous named sibling"
        );
        assert_eq!(
            flat_index(flat.next_sibling()),
            index(native.next_sibling()),
            "{here}: next sibling"
        );
        for position in [0, 1, native.child_count().saturating_sub(1) as u32] {
            assert_eq!(
                flat_index(flat.child(position)),
                index(native.child(position)),
                "{here}: child {position}"
            );
            assert_eq!(
                flat_index(flat.named_child(position)),
                index(native.named_child(position)),
                "{here}: named child {position}"
            );
            assert_eq!(
                flat.field_name_for_child(position),
                native.field_name_for_child(position),
                "{here}: field of child {position}"
            );
        }
        if native.child_count() > 0 {
            for name in &fields {
                let before = NATIVE_READS.with(std::cell::Cell::get);
                assert_eq!(
                    flat_index(flat.child_by_field_name(name)),
                    index(native.child_by_field_name(name)),
                    "{here}: field {name}"
                );
                through_native += usize::from(NATIVE_READS.with(std::cell::Cell::get) != before);
                let ours: Vec<u32> = flat
                    .children_by_field_name(name, &mut flat.walk())
                    .map(|node| node.index)
                    .collect();
                let theirs: Vec<u32> = native
                    .children_by_field_name(name, &mut native_cursor)
                    .map(|node| by_id[&node.id()])
                    .collect();
                assert_eq!(ours, theirs, "{here}: every {name}");
            }
        }
        let (start, end) = (native.start_byte(), native.end_byte());
        let middle = start + (end - start) / 2;
        let root = tree.root_node();
        for (from, to) in [
            (start, end),
            (start, start),
            (end, end),
            (middle, end),
            (start, middle),
        ] {
            assert_eq!(
                flat_index(root.descendant_for_byte_range(from, to)),
                index(tree.native.root_node().descendant_for_byte_range(from, to)),
                "{here}: smallest node over {from}..{to}"
            );
        }
        if at % 64 == 0 {
            assert_eq!(flat.start_position(), native.start_position(), "{here}");
        }
    }
    (natives.len(), through_native)
}

/// One file per grammar, plus the shapes [`FIELD_OVERLAPS`] exists for.
const SAMPLES: &[(&str, &str)] = &[
    ("python", "import os\n@dec\nclass A(B):\n    \"\"\"doc\"\"\"\n    def f(self, a=1, *b):\n        if a:\n            pass\n        elif b:\n            return [x for x in b if x]\n        else:\n            raise E\n        # tail\n\ntry:\n    f()\nexcept E as e:\n    pass\nfinally:\n    g()\nmatch p:\n    case [1, *r] if r: pass\n    case {'k': v}: pass\nif a not in b and c is not d: pass\n"),
    ("javascript", "import a, {b as c} from 'x'\nconst {d, e: [f]} = g?.h(1)\nclass K extends L { #p = 1; get q() { return this.#p } }\nfor (const i of j) { i.k`t${i}` } // c\nexport default async (x) => ({...x})\n"),
    ("typescript", "import type {A} from 'a'\n@Dec({x: 1})\nexport class B<T> extends C implements D { constructor(private readonly e: E) { super() } @Input() f?: string }\nenum G { H = 1 }\ntype I = { [k in J]?: K }\na.b.c<D>(e)!.f\nlet g = (h: typeof i.j.k, l: typeof m['n'], o?: typeof p.q()) => -1\ntype R = typeof s.t<U> | -1\n"),
    ("tsx", "const A = ({b}: P) => <C.D e={b} {...f}>text {g(b)}<H /></C.D>\n"),
    ("rust", "use a::{b, c as d};\n#[derive(Debug)]\npub struct S<T: X>(pub T, u8);\nimpl<T> Tr for S<T> where T: X { fn f(&self) -> Result<(), E> { let Some(x) = self.0? else { return Ok(()) }; m!(x, { y }); match x { A { b, .. } if b => 1, _ => 2 }; } }\n"),
    ("go", "package p\nimport (\n\tf \"fmt\"\n)\ntype T[K any] struct { A, B int `j:\"a\"`; *C }\nfunc (t *T[K]) M(a, b int, c ...string) (n int, err error) { for i := range a { go f.Println(i) }; return }\n"),
    ("hcl", "resource \"a\" \"b\" {\n  c = var.d[0].e\n  f { g = [for h in i : h] }\n}\n"),
    ("astro", "---\nconst a = 1\n---\n<div class=\"x\">{a}</div>\n"),
    ("vue", "<template><a :b=\"c\">{{ d }}</a></template>\n<script>export default {}</script>\n"),
    ("liquid", "{% for a in b limit: 2 %}{{ a.c | d: 1 }}{% endfor %}{% render 'x' with y as z %}{% render 'x' for y as z %}\n"),
    ("kotlin", "package p\nimport a.b as c\nclass A(val x: Int) : B(x), C by d { companion object { fun f() = x?.let { it + 1 } } }\n"),
    ("svelte", "<script>let a = 1</script>\n{#each b as c, i (c.id)}<D on:click={e} bind:f />{:else}x{/each}\n"),
    ("java", "package p;\nimport static a.B.*;\n@X(y = 1) public class C<T> extends D implements E { int f, g[] = {1}; <U> void h(final int... i) throws J { K::l; new M() { }; } }\n"),
    ("csharp", "using A = B.C;\nnamespace D;\npublic record E(int F) : G<H> { public I J { get; init; } async Task K() { await L?.M(n: 1); var (o, p) = q; } }\n"),
    ("php", "<?php\nnamespace A;\nuse B\\{C, D as E};\nclass F extends G { use H; public function __construct(private int $i = 1) { $this->j()?->k; static fn($l) => $l; } }\n"),
    ("ruby", "module A\n  class B < C\n    attr_reader :d\n    def e(f, g: 1, &h)\n      -i ** 2 if not j\n      k.l { |m| m&.n }\n    end\n  end\nend\n"),
    ("c", "#include <a.h>\n#define F(x) g(x)\ntypedef struct s { int a[2]; } s_t;\nstatic int (*f)(int), *h(void (*)(int), int (*q)[3]);\nint m(void) { return n(&o->p); }\n"),
    ("cpp", "namespace a::b { template <class T> class C : public D<T> { public: C() : x(1) {} ~C(); T operator+(const T&) const; }; using E = F; }\nauto l = [&](int i) { return i; };\n"),
    ("objc", "#import <A/B.h>\n@interface C : D <E>\n@property (nonatomic) int f;\n- (void)g:(int)h with:(id)i;\n@end\nvoid (*k)(int (*)(int));\nint *m(int);\n"),
    ("cuda", "__global__ void f(int *a) { a[threadIdx.x] = 1; }\nvoid g() { f<<<1, 2>>>(b); }\n"),
    ("swift", "import A\n@B public final class C<T: D>: E where T.F == G {\n  let (h, i) = j, k: L? = nil\n  init?(m n: Int = 1) throws { guard let o = p as? Q, r else { return } }\n  var s: [T] { get { t.map { $0 } } }\n  subscript(u: Int) -> V { u }\n}\nfor case let (w, x) in y where w { switch z { case .a(let b): c?.d() default: break } }\ndo { try e() } catch let f as G { }\nif #available(iOS 1, *) { }\nlet g = [h: i, \"j\": .k]\n"),
    ("scala", "package a\nimport b.{c => d}\ncase class E[T](f: Int)(using g: H) extends I(1), J derives K:\n  def l(m: Int): N = m match\n    case O(p) if p => q\n    case _ => r\nenum S { case T(u: Int) extends S; case V, W }\ntrait X { type Y <: Z; val a, b: Int }\ngiven c: D with { def e = 1 }\nextension (f: G) def h: I = f\n"),
    ("dart", "import 'a.dart' as b show c;\nclass D<T> extends E with F implements G { final int h; D(this.h) : super(); factory D.i() => D(1); Future<void> j() async { await k?.l(); } }\n"),
    ("pascal", "unit A;\ninterface\nuses B;\ntype C = class(D) procedure E(F: Integer); end;\nimplementation\nprocedure C.E(F: Integer);\nbegin G(F); end;\nend.\n"),
    ("lua", "local a, b = 1, function(c) return c end\nlocal function d(e, ...) f.g:h(e) end\nfunction i.j:k() end\nlocal l <const> = { m = 1, [2] = 3, 4 }\nfor n, o in pairs(p) do goto q end ::q::\n"),
    ("luau", "local a: number = 1\nlocal function b<T>(c: T): T return c end\ntype D = { e: string }\nfunction f(g, ...) end\nexport type H<I> = I | nil\n"),
    ("r", "library(a)\nb <- function(c, d = 1, ...) { e$f(c)[[1]] }\n"),
    ("cfml", "<cfcomponent><cffunction name=\"a\"><cfset b = c(d)></cffunction></cfcomponent>\n"),
    ("erlang", "-module(a).\n-export([b/1]).\n-doc \"text\".\n-record(c, {d = 1 :: integer()}).\n-spec b(X) -> Y when X :: atom().\n-comment(\"x\").\nb(#c{d = E}) when E > 1 -> F = fun g/1, h:i(E); b(_) -> ok.\n"),
    ("solidity", "pragma solidity ^0.8.0;\nimport {A as B} from \"c\";\ncontract D is E(1) { mapping(address => uint) public f; event G(uint indexed h); function i(uint j) external returns (uint k) { emit G(j); return l.m{value: 1}(j); } }\n"),
    ("nix", "{ a ? 1, b, ... }@c: let d = e: e + 1; inherit (f) g; in rec { h.i = with j; k d; \"l${m}\" = [ n ]; }\n"),
    ("shell", "#!/bin/sh\nf() { local a=$1; g \"$a\" | h > i 2>&1; }\nfor j in *; do case $j in k*) l;; esac; done\nm <<EOF\nn $o\nEOF\n"),
    ("sql", "create table a (b int primary key, c my_type references d(e));\nselect f.g as h, count(*) from i f left join j on f.k = j.l where m in (select 1) order by n;\ncreate function o(p int) returns int as $$ select 1 $$ language sql;\n"),
    ("protobuf", "syntax = \"proto3\";\npackage a;\nmessage B { repeated C d = 1; oneof e { int32 f = 2; } }\nservice G { rpc H(B) returns (stream C); }\n"),
    ("powershell", "function A { param([string]$b = 'c') Get-D -E $b | % { $_.F() } }\nclass G { [int]$h; I() {} }\n"),
];

#[test]
fn the_flat_tree_answers_as_tree_sitter_does() {
    let sampled: BTreeSet<&str> = SAMPLES.iter().map(|(lang, _)| *lang).collect();
    let mut asked_natively = 0;
    for lang in GRAMMAR_LANGUAGE_KEYS {
        if grammar_for(lang).is_none() {
            continue;
        }
        assert!(sampled.contains(lang), "{lang} has no sample");
    }
    for (lang, source) in SAMPLES {
        if grammar_for(lang).is_none() {
            continue;
        }
        let whole = parsed(lang, source);
        assert_same_answers(lang, &whole);
        asked_natively += assert_same_answers(lang, &whole).1;
        // Broken text: errors, missing tokens and zero-width nodes.
        for cut in 1..8 {
            let mut at = source.len() * cut / 8;
            while !source.is_char_boundary(at) {
                at -= 1;
            }
            assert_same_answers(lang, &parsed(lang, &source[..at]));
            assert_same_answers(lang, &parsed(lang, &source[at..]));
        }
        assert_same_answers(lang, &parsed(lang, ""));
    }
    assert!(
        asked_natively > 0,
        "no sample reached an overlapping field, so the fallback went unchecked"
    );
}

/// The same comparison over real files. `DEVMAP_SYNTAX_CORPUS` names a tree.
#[test]
#[ignore = "needs DEVMAP_SYNTAX_CORPUS, and minutes"]
fn the_flat_tree_answers_as_tree_sitter_does_over_a_corpus() {
    use rayon::prelude::*;
    let root = std::env::var_os("DEVMAP_SYNTAX_CORPUS").expect("DEVMAP_SYNTAX_CORPUS is set");
    let (sources, _) = crate::collect_sources_with_report(Path::new(&root)).expect("a tree");
    let compared: Vec<(&str, usize, usize)> = sources
        .par_iter()
        .filter(|(path, _)| !crate::wiring::is_minified_bundle(path))
        .filter_map(|(path, source)| {
            let lang = crate::detect_language(Path::new(path));
            grammar_for(lang)?;
            let (nodes, asked) = assert_same_answers(path, &parsed(lang, source));
            Some((lang, nodes, asked))
        })
        .collect();
    let mut by_language: BTreeMap<&str, (usize, usize, usize)> = BTreeMap::new();
    for (lang, nodes, asked) in compared {
        let row = by_language.entry(lang).or_default();
        *row = (row.0 + 1, row.1 + nodes, row.2 + asked);
    }
    println!("language: (files, nodes, field questions answered natively)");
    println!("{by_language:#?}");
    assert!(!by_language.is_empty(), "nothing was compared");
}

/// tree-sitter knows a node's child counts, and that its rule has no such
/// field, without looking at a child. Each statement of a file asks the root,
/// so one look at every child made a long file quadratic.
#[test]
fn a_wide_node_is_asked_without_reading_its_children() {
    let lines = 5_000;
    let source = "v = 1\ndel v\n".repeat(lines);
    let tree = parsed("python", &source);
    let root = tree.root_node();
    let names: Vec<&str> = root
        .tree
        .grammar
        .fields
        .iter()
        .map(|(name, _)| *name)
        .collect();
    assert!(names.len() > 20, "{names:?}");
    let before = (CHILD_READS.get(), NATIVE_READS.get());
    assert_eq!(root.child_count(), 2 * lines);
    assert_eq!(root.named_child_count(), 2 * lines);
    for name in names {
        assert!(root.child_by_field_name(name).is_none(), "{name}");
    }
    assert_eq!((CHILD_READS.get(), NATIVE_READS.get()), before);
}

#[test]
fn ids_are_not_reused_after_a_tree_is_dropped() {
    let mut seen = BTreeSet::new();
    for _ in 0..64 {
        let tree = parsed("rust", "fn a() {}");
        assert!(seen.insert(tree.root_node().id()));
    }
}

#[test]
fn a_flatten_past_the_deadline_latches_the_overrun() {
    use crate::treesitter::{walk_overran, BudgetGuard};
    let source = "f();\n".repeat(FLATTEN_CHECK_STRIDE);
    let _budget = BudgetGuard::arm(std::time::Instant::now());
    let short = parsed("rust", "fn a() {}");
    assert!(!walk_overran(), "a small tree reads no clock");
    assert_eq!(
        short.records.len(),
        short.native.root_node().descendant_count()
    );
    let tree = parsed("rust", &source);
    assert!(walk_overran(), "a large one stops and says so");
    assert!(tree.records.len() < tree.native.root_node().descendant_count());
    // What was copied is still a tree: every subtree closes inside its parent.
    let end = tree.records.len() as u32;
    assert_eq!(tree.records[0].subtree_end, end);
    assert!(tree.records.iter().all(|record| record.subtree_end <= end));
}

/// `parser.c` of the grammar behind `lang`, from the registry it was compiled
/// from or this workspace's vendored copy.
fn grammar_source(lang: &str) -> PathBuf {
    if matches!(lang, "vue" | "liquid") {
        return Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../vendor/grammars")
            .join(lang)
            .join("parser.c");
    }
    let identity = crate::cache::base_grammar_identity(lang);
    let mut words = identity.split(['@', ':', '|', ' ', '#']);
    let (package, version) = (words.next().unwrap_or(""), words.next().unwrap_or(""));
    let home = std::env::var_os("CARGO_HOME").map_or_else(
        || {
            let user = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
            PathBuf::from(user.expect("a home directory")).join(".cargo")
        },
        PathBuf::from,
    );
    let sub = match lang {
        "typescript" => "typescript/src",
        "tsx" => "tsx/src",
        "php" => "php/src",
        "cfml" => "cfml/src",
        _ => "src",
    };
    std::fs::read_dir(home.join("registry/src"))
        .expect("cargo's registry sources")
        .flatten()
        .map(|registry| {
            let package = registry.path().join(format!("{package}-{version}"));
            package.join(sub).join("parser.c")
        })
        .find(|path| path.is_file())
        .unwrap_or_else(|| panic!("no parser.c for {lang} ({identity})"))
}

/// `(outer, inner)` field pairs a production of this grammar puts on one child.
fn overlaps_in(parser: &str) -> BTreeMap<String, BTreeSet<String>> {
    let table = |name: &str| -> &str {
        let Some(start) = parser.find(&format!(" {name}[")) else {
            return "";
        };
        let body = &parser[start..];
        &body[..body.find("\n};").expect("the table ends")]
    };
    let number = |text: &str, after: &str| -> Option<usize> {
        let tail = &text[text.find(after)? + after.len()..];
        let digits = tail.find(|c: char| !c.is_ascii_digit())?;
        tail[..digits].parse().ok()
    };
    let mut entries: BTreeMap<usize, (String, usize, bool)> = BTreeMap::new();
    let mut at = 0;
    for line in table("ts_field_map_entries").lines() {
        if let Some(index) = number(line, "[").filter(|_| line.trim_end().ends_with("] =")) {
            at = index;
        }
        for entry in line.split("{field_").skip(1) {
            let (name, rest) = entry.split_once(", ").expect("a child index");
            let child = rest.split([',', '}']).next().and_then(|n| n.parse().ok());
            let inherited = rest.contains(".inherited = true");
            entries.insert(at, (name.into(), child.expect("a number"), inherited));
            at += 1;
        }
    }
    let mut found: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for line in table("ts_field_map_slices").lines() {
        let (Some(index), Some(length)) = (number(line, ".index = "), number(line, ".length = "))
        else {
            continue;
        };
        let slice: Vec<_> = (index..index + length).map(|at| &entries[&at]).collect();
        for (at, (outer, child, inherited)) in slice.iter().enumerate() {
            if *inherited {
                continue;
            }
            for (other, (inner, other_child, inner_inherited)) in slice.iter().enumerate() {
                if other == at || other_child != child {
                    continue;
                }
                if inner == outer {
                    // The first entry wins natively, and the direct one is
                    // first, so the node the cursor names `outer` is right.
                    assert!(*inner_inherited && other > at, "{outer} is inherited first");
                    continue;
                }
                assert!(*inner_inherited, "{outer} and {inner} both name one child");
                found
                    .entry(outer.clone())
                    .or_default()
                    .insert(inner.clone());
            }
        }
    }
    found
}

#[test]
fn the_overlap_table_matches_the_linked_grammars() {
    for lang in GRAMMAR_LANGUAGE_KEYS {
        if grammar_for(lang).is_none() {
            continue;
        }
        let path = grammar_source(lang);
        let parser = std::fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("{} is unreadable: {error}", path.display()));
        let listed: BTreeMap<String, BTreeSet<String>> = FIELD_OVERLAPS
            .iter()
            .filter(|(key, ..)| **key == **lang)
            .map(|(_, outer, inner)| {
                let inner = inner.iter().map(|name| name.to_string()).collect();
                (outer.to_string(), inner)
            })
            .collect();
        assert_eq!(listed, overlaps_in(&parser), "FIELD_OVERLAPS for {lang}");
    }
}

#[test]
fn the_default_alias_table_matches_the_linked_grammars() {
    for lang in GRAMMAR_LANGUAGE_KEYS {
        if grammar_for(lang).is_none() {
            continue;
        }
        let path = grammar_source(lang);
        let parser = std::fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("{} is unreadable: {error}", path.display()));
        let tokens = parser.split("#define TOKEN_COUNT ").nth(1);
        let tokens: usize = tokens
            .and_then(|tail| tail.split_whitespace().next())
            .and_then(|count| count.parse().ok())
            .expect("a token count");
        // `  sym__rule = 7,` in the enum, `[sym__rule] = "name",` in the names
        // and `[sym__rule] = sym_other,` in the public symbol map.
        let id = |symbol: &str| -> usize {
            let tail = parser.split(&format!("\n  {symbol} = ")).nth(1);
            let number = tail.and_then(|tail| tail.split(',').next());
            number.and_then(|n| n.parse().ok()).expect("an enum value")
        };
        let section = |name: &str| {
            let body = parser.split(&format!(" {name}[] = {{")).nth(1);
            body.and_then(|body| body.split("\n};").next())
                .expect("a symbol table")
        };
        let public = section("ts_symbol_map");
        let derived: BTreeSet<&str> = section("ts_symbol_names")
            .lines()
            .filter_map(|line| line.trim().strip_prefix("[sym__"))
            .filter_map(|line| line.split_once("] = \""))
            .map(|(rule, name)| (rule, name.trim_end_matches("\",")))
            .filter(|(rule, name)| {
                !name.starts_with('_')
                    && public.contains(&format!("[sym__{rule}] = sym__{rule},"))
                    && id(&format!("sym__{rule}")) >= tokens
            })
            .map(|(_, name)| name)
            .collect();
        let derived: BTreeSet<String> = derived.iter().map(|name| name.to_string()).collect();
        assert_eq!(
            listed(DEFAULT_ALIASES, lang),
            derived,
            "DEFAULT_ALIASES for {lang}"
        );
    }
}

/// Fields a cursor reports on the children of hidden rule `rule`: written on
/// them there, or inside another hidden rule, and not across an alias, whose
/// node keeps its fields to itself.
fn written_fields(
    rules: &serde_json::Value,
    rule: &serde_json::Value,
    hidden: &dyn Fn(&str) -> bool,
    seen: &mut Vec<String>,
    out: &mut BTreeSet<String>,
) {
    let name = || rule["name"].as_str().expect("a name").to_string();
    match rule["type"].as_str().expect("a rule type") {
        "FIELD" => {
            out.insert(name());
        }
        "ALIAS" if rule["content"]["type"] == "SYMBOL" => return,
        "SYMBOL" => {
            let name = name();
            if hidden(&name) && !rules[&name].is_null() && !seen.contains(&name) {
                seen.push(name.clone());
                written_fields(rules, &rules[&name], hidden, seen, out);
                seen.pop();
            }
            return;
        }
        _ => {}
    }
    let members = rule["members"].as_array().into_iter().flatten();
    for inner in members.chain(rule.get("content")) {
        written_fields(rules, inner, hidden, seen, out);
    }
}

/// `grammar.json` of every linked grammar that has fields at all.
fn grammar_rules() -> Vec<(&'static str, serde_json::Value)> {
    let linked = GRAMMAR_LANGUAGE_KEYS
        .iter()
        .filter(|lang| grammar_for(lang).is_some_and(|(_, language)| language.field_count() > 0));
    linked
        .map(|lang| {
            let path = grammar_source(lang).with_file_name("grammar.json");
            let text = std::fs::read_to_string(&path)
                .unwrap_or_else(|error| panic!("{} is unreadable: {error}", path.display()));
            (*lang, serde_json::from_str(&text).expect("a grammar"))
        })
        .collect()
}

fn names_in(value: &serde_json::Value) -> BTreeSet<String> {
    let names = value.as_array().into_iter().flatten();
    names
        .filter_map(|name| Some(name.as_str()?.to_string()))
        .collect()
}

/// Whether a rule name is one whose node does not appear in the tree.
fn hidden_rules(grammar: &serde_json::Value) -> impl Fn(&str) -> bool {
    let (supertypes, inline) = (
        names_in(&grammar["supertypes"]),
        names_in(&grammar["inline"]),
    );
    move |name| name.starts_with('_') || inline.contains(name) || supertypes.contains(name)
}

fn listed(table: &[(&str, &[&str])], lang: &str) -> BTreeSet<String> {
    let rows = table.iter().filter(|(key, _)| *key == lang);
    rows.flat_map(|(_, names)| names.iter().map(|name| name.to_string()))
        .collect()
}

#[test]
fn the_supertype_field_table_matches_the_linked_grammars() {
    for (lang, grammar) in grammar_rules() {
        let hidden = hidden_rules(&grammar);
        let rules = &grammar["rules"];
        let mut derived = BTreeSet::new();
        // A rule spelled with an underscore was hidden from the start.
        for supertype in names_in(&grammar["supertypes"])
            .iter()
            .filter(|name| !name.starts_with('_'))
        {
            let mut seen = vec![supertype.clone()];
            written_fields(rules, &rules[supertype], &hidden, &mut seen, &mut derived);
        }
        assert_eq!(
            listed(SUPERTYPE_FIELDS, lang),
            derived,
            "SUPERTYPE_FIELDS for {lang}"
        );
    }
}

/// The fields of every hidden rule named under an alias in `rule`.
fn collect_lent(
    rules: &serde_json::Value,
    rule: &serde_json::Value,
    aliased: bool,
    hidden: &dyn Fn(&str) -> bool,
    out: &mut BTreeSet<String>,
) {
    if rule["type"] == "SYMBOL" && aliased {
        let name = rule["name"].as_str().expect("a name");
        if hidden(name) && !rules[name].is_null() {
            let mut seen = vec![name.to_string()];
            every_field(rules, &rules[name], hidden, &mut seen, out);
        }
    }
    let aliased = aliased || rule["type"] == "ALIAS";
    let members = rule["members"].as_array().into_iter().flatten();
    for inner in members.chain(rule.get("content")) {
        collect_lent(rules, inner, aliased, hidden, out);
    }
}

/// Every field written in `rule` or in a hidden rule it reaches.
fn every_field(
    rules: &serde_json::Value,
    rule: &serde_json::Value,
    hidden: &dyn Fn(&str) -> bool,
    seen: &mut Vec<String>,
    out: &mut BTreeSet<String>,
) {
    if rule["type"] == "FIELD" {
        out.insert(rule["name"].as_str().expect("a name").to_string());
    }
    if rule["type"] == "SYMBOL" {
        let name = rule["name"].as_str().expect("a name");
        if hidden(name) && !rules[name].is_null() && !seen.iter().any(|known| known == name) {
            seen.push(name.to_string());
            every_field(rules, &rules[name], hidden, seen, out);
            seen.pop();
        }
    }
    let members = rule["members"].as_array().into_iter().flatten();
    for inner in members.chain(rule.get("content")) {
        every_field(rules, inner, hidden, seen, out);
    }
}

#[test]
fn the_lent_field_table_matches_the_linked_grammars() {
    for (lang, grammar) in grammar_rules() {
        let hidden = hidden_rules(&grammar);
        let mut derived = BTreeSet::new();
        for rule in grammar["rules"].as_object().expect("rules").values() {
            collect_lent(&grammar["rules"], rule, false, &hidden, &mut derived);
        }
        assert_eq!(listed(LENT_FIELDS, lang), derived, "LENT_FIELDS for {lang}");
    }
}
