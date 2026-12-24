// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0
//! Generates conflicts and compares the tiered resolver with the mechanical one
//! it replaced. Built and run by `run.mjs`.
//!
//! Columns: `old` and `new` are how many cases each resolved. `new-only` counts
//! what a Tier 1 rule resolved and the old resolver refused, for the kinds the
//! old one handled; it must be 0. A `*` marks a kind the old resolver never
//! handled, and `functions` counts what the separate-function rule resolved.
//!
//! `failed` counts results that break one of these, by group, and must be 0:
//! - except in JSON and TOML, every line is there as often as it should be: `ours + theirs - base`, so
//!   both sides' changes are present and nothing was lost, invented or restored;
//! - each side's own order of lines is kept, and an import file keeps every base
//!   line in order and its blank lines;
//! - the line endings and the final newline are the file's own;
//! - in JSON and TOML every entry has the value and the comments that a three-way
//!   merge made here, entry by entry and with its own reader, gives it, in an order
//!   a side gave them. Outside lockfiles both sides only added entries or changed
//!   values, never the same one, nor a comment in a table the other touched;
//! - in JSON and TOML neither side names an entry the other touched;
//! - a `yarn.lock` is the base plus the entries only one side added;
//! - for functions, neither side calls or changes a function the other changed or
//!   added, and the code after the last function stays last;
//! - for names, everything a side wrote or imported refers in the merged file to
//!   what it referred to in that side's version: the same import, the same function
//!   with the same text, or no import at all. No name is imported twice that each
//!   side imported once. How the file reads is worked out here, from its text and a
//!   table of what each import brings in;
//! - where both resolvers answer, the contents are equal.
mod codeintel;
mod devmap;
mod diff;
mod engine;

use engine::conflict_resolver::{resolve_conflict_file, ResolutionTier};
use engine::land_proposals::{mechanical_resolver::resolve_mechanical_stages, ConflictFileKey};
use std::collections::{BTreeMap, BTreeSet};

type Function = (String, usize, usize);

/// Asks both resolvers about one file whose base has `functions`, given as name,
/// first line and last line. A name can follow its kind, as in `Class Job`.
fn resolve(
    path: &str,
    functions: &[Function],
    sides: [&str; 3],
) -> (Option<String>, Option<(String, ResolutionTier)>) {
    let [base, ours, theirs] = sides.map(str::as_bytes);
    let old = resolve_mechanical_stages(path, base, ours, theirs)
        .map(|(_, bytes)| String::from_utf8(bytes).unwrap());

    let starts: Vec<usize> = std::iter::once(0)
        .chain(sides[0].match_indices('\n').map(|(at, _)| at + 1))
        .collect();
    let symbols = functions
        .iter()
        .map(|(name, first, last)| devmap_store::StoredSymbol {
            name: name.rsplit(' ').next().unwrap_or(name).into(),
            kind: name
                .split_once(' ')
                .map_or("Function", |(kind, _)| kind)
                .into(),
            span_start: starts[*first],
            span_end: starts[*last] + sides[0][starts[*last]..].lines().next().unwrap_or("").len(),
            content_hash: devmap_extract::source_identity(sides[0]),
        });
    codeintel::FUNCTIONS.with(|slot| slot.replace(symbols.collect()));
    let oid = |digit: &str| digit.repeat(40);
    let mode = || "100644".to_string();
    let key = ConflictFileKey {
        path: path.into(),
        base_oid: oid("1"),
        ours_oid: oid("2"),
        theirs_oid: oid("3"),
        base_mode: mode(),
        ours_mode: mode(),
        theirs_mode: mode(),
    };
    let repo = std::path::Path::new("/comparison");
    let new = resolve_conflict_file(repo, &key, Some(base), Some(ours), Some(theirs));
    let new = new
        .verdict
        .resolved_bytes
        .map(|bytes| (String::from_utf8(bytes).unwrap(), new.tier.unwrap()));
    (old, new)
}

pub struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn n(&mut self, n: usize) -> usize {
        (self.next() >> 11) as usize % n.max(1)
    }
    fn p(&mut self, pct: usize) -> bool {
        self.n(100) < pct
    }
    fn pick<'a, T: ?Sized>(&mut self, v: &[&'a T]) -> &'a T {
        v[self.n(v.len())]
    }
}

struct Lang {
    ext: &'static str,
    pre: &'static [&'static str],
    plain: &'static [&'static str],
    special: &'static [&'static str],
    sep: &'static [&'static str],
    body: &'static [&'static str],
    go: bool,
}
const TS: Lang = Lang {
    ext: "ts",
    go: false,
    pre: &[
        // REUSE-IgnoreStart
        "// SPDX-License-Identifier: MIT",
        // REUSE-IgnoreEnd
        "'use strict';",
        "/* eslint-disable */",
        "#!/usr/bin/env node",
    ],
    plain: &[
        "import a from 'a';",
        "import b from 'b';",
        "import { c } from 'c';",
        "import { d, e } from 'd';",
        "import * as f from \"f\";",
        "import type { G } from './g';",
        "import h from 'h'",
        "import {i} from '../i';",
        "import j, { k } from 'j';",
        "import z from './z';",
        "import m from 'm';",
        "import n from 'n';",
    ],
    special: &[
        "import './polyfill';",
        "import './styles.css';",
        "import \"reflect-metadata\";",
        "import './overrides.css'; // must win over anything from './App'",
        "import a1 from 'a1'; sideEffect();",
        "import a2 from 'a2'; import b2 from 'b2';",
        "import a3 from 'a3'; // eslint-disable-line",
        "import a4 from 'a4'; /* keep first */",
        "export { x } from './x';",
        "import cfg from './cfg.json' with { type: 'json' };",
        "import {",
        "const fs = require('fs');",
        "await import('./x');",
        "import a5 from 'a5' // @ts-ignore",
        "import t = require('t');",
    ],
    sep: &[
        "",
        "",
        "",
        "// eslint-disable-next-line",
        "// @ts-expect-error",
        "// --- group ---",
        "/* istanbul ignore next */",
        "init();",
    ],
    body: &[
        "export function main() {",
        "  return a;",
        "}",
        "",
        "const x = 1;",
    ],
};
const RS: Lang = Lang {
    ext: "rs",
    go: false,
    pre: &[
        // REUSE-IgnoreStart
        "// SPDX-License-Identifier: MIT",
        // REUSE-IgnoreEnd
        "//! Docs.",
        "#![allow(dead_code)]",
    ],
    plain: &[
        "use a::A;",
        "use b::B;",
        "use std::fs;",
        "use std::io::{self, Read};",
        "use crate::x::Y;",
        "use super::z;",
        "use c::*;",
        "use d as e;",
        "use std::path::Path;",
        "use zed::Z;",
        "use ::g::G;",
    ],
    special: &[
        "pub use p::P;",
        "use q::Q; // needed",
        "use r::R; use s::S;",
        "#[cfg(test)] use t::T;",
        "extern crate u;",
        "mod v;",
        "use w::{",
        "macro_rules! m { () => {} }",
        "use x::X /* c */;",
    ],
    sep: &[
        "",
        "",
        "",
        "#[cfg(unix)]",
        "#[cfg(test)]",
        "#[allow(unused_imports)]",
        "// group",
        "#[macro_use]",
        "mod early;",
    ],
    body: &["fn main() {", "    a();", "}", "", "const N: u8 = 1;"],
};
const PY: Lang = Lang {
    ext: "py",
    go: false,
    pre: &[
        "#!/usr/bin/env python3",
        "\"\"\"Docs.\"\"\"",
        "# -*- coding: utf-8 -*-",
        "from __future__ import annotations",
    ],
    plain: &[
        "import os",
        "import sys",
        "import json as j",
        "from a import b",
        "from c import d, e",
        "from . import f",
        "from .g import h",
        "import numpy as np",
        "from z import *",
        "import abc",
        "import re",
    ],
    special: &[
        "from __future__ import annotations",
        "import os; os.environ['X'] = '1'",
        "import matplotlib; matplotlib.use('Agg')",
        "import k  # type: ignore",
        "import l  # noqa: F401",
        "from m import (n, o)",
        "from p import \\",
        "import q; import r",
        "import sitecustom; sitecustom.install()",
        "    import s",
        "matplotlib.use('Agg')",
        "sys.path.insert(0, 'x')",
    ],
    sep: &[
        "",
        "",
        "",
        "# type: ignore",
        "# isort: off",
        "sys.path.insert(0, 'x')",
        "try:",
        "if TYPE_CHECKING:",
        "matplotlib.use('Agg')",
        "@decorator",
    ],
    body: &["def main():", "    return 1", "", "X = 1"],
};
const GO: Lang = Lang {
    ext: "go",
    go: true,
    pre: &["// Copyright", "//go:build linux", ""],
    plain: &[
        "\"fmt\"",
        "\"os\"",
        "\"io\"",
        "\"context\"",
        "\"a/b\"",
        "al \"c/d\"",
        "\"net/http\"",
        "zz \"z/z\"",
        "\"strings\"",
        "\"errors\"",
    ],
    special: &[
        "_ \"embed\"",
        "_ \"net/http/pprof\"",
        ". \"dot/pkg\"",
        "\"q\" // comment",
        "_ \"github.com/lib/pq\"",
        "\"C\" // cgo",
        "`raw/path`",
        "\"x\"; \"y\"",
    ],
    sep: &[
        "",
        "",
        "",
        "// group",
        "//nolint:revive",
        "// #include <stdio.h>",
        "\t// indented",
    ],
    body: &["func main() {", "\tfmt.Println()", "}", "", "var x = 1"],
};
const C: Lang = Lang {
    ext: "c",
    go: false,
    pre: &["/* license */", "#pragma once"],
    plain: &[
        "#include <stdio.h>",
        "#include <stdlib.h>",
        "#include \"a.h\"",
        "#include \"b.h\"",
        "#include <windows.h>",
    ],
    special: &["#define X 1", "#include \"config.h\" // first", "#undef Y"],
    sep: &["", "#ifdef UNIX", "#endif", "#if 0"],
    body: &["int main(void) {", "  return 0;", "}"],
};
const CSS: Lang = Lang {
    ext: "css",
    go: false,
    pre: &["@charset \"utf-8\";"],
    plain: &[
        "@import 'a.css';",
        "@import 'b.css';",
        "@import url(\"c.css\");",
    ],
    special: &["@import 'print.css' print;", "@layer base;"],
    sep: &["", "/* c */"],
    body: &["body { color: red; }", ".a { }"],
};

fn gen_imports(r: &mut Rng, l: &Lang) -> [String; 3] {
    let wrap = |s: &str, block: bool| {
        if !l.go {
            s.to_string()
        } else if block {
            format!("\t{s}")
        } else {
            format!("import {s}")
        }
    };
    let mut lines: Vec<String> = vec![]; // base
    for _ in 0..r.n(3) {
        lines.push(r.pick(l.pre).to_string());
    }
    if l.go {
        lines.push("package main".into());
        lines.push("".into());
    }
    let block = l.go && r.p(75);
    if block {
        lines.push("import (".into());
    }
    let special_pct = r.pick(&[&0usize, &0, &8, &30]).to_owned();
    let sorted = r.p(50);
    let first = lines.len();
    for g in 0..1 + r.n(3) {
        if g > 0 || r.p(20) {
            lines.push(r.pick(l.sep).to_string());
            if r.p(15) {
                lines.push(r.pick(l.sep).to_string());
            }
        }
        let mut grp: Vec<String> = (0..r.n(5))
            .map(|_| {
                let s = if r.p(special_pct) {
                    r.pick(l.special)
                } else {
                    r.pick(l.plain)
                };
                wrap(s, block)
            })
            .collect();
        if sorted {
            grp.sort();
            grp.dedup();
        } else if r.p(90) {
            let mut seen = BTreeSet::new();
            grp.retain(|x| seen.insert(x.clone()));
        }
        lines.extend(grp);
    }
    let last = lines.len();
    if block {
        lines.push(")".into());
    }
    if r.p(90) {
        lines.push("".into());
    }
    for b in l.body {
        lines.push(b.to_string());
    }
    let focus = first + r.n(last - first + 1);
    let trailing = r.p(90);
    let odd = r.p(12);
    let side = |r: &mut Rng, base: &[String]| -> (Vec<String>, u8) {
        let mut v = base.to_vec();
        for k in 0..1 + r.n(3) {
            let jitter = r.n(3);
            let at = (focus + if r.p(50) { 0 } else { jitter }).min(v.len());
            let plain = |r: &mut Rng| wrap(r.pick(l.plain), block);
            match if odd || k == 0 && r.p(4) { r.n(12) } else { 0 } {
                0 | 1 | 2 => {
                    let s = if r.p(special_pct) {
                        wrap(r.pick(l.special), block)
                    } else {
                        plain(r)
                    };
                    if !v.contains(&s) || r.p(5) {
                        let at = if sorted && at > first && r.p(70) {
                            let mut a = at.min(v.len());
                            while a > first && v[a - 1] > s && v[a - 1] != "" {
                                a -= 1
                            }
                            a
                        } else {
                            at
                        };
                        v.insert(at, s);
                    }
                }
                3 => {
                    v.insert(at, "".into());
                    let s = plain(r);
                    v.insert(at + 1, s);
                }
                4 => {
                    if at < v.len() {
                        v.remove(at);
                    }
                }
                5 => {
                    if at < v.len() {
                        v[at] = plain(r);
                    }
                }
                6 => {
                    if v.len() >= l.body.len() {
                        let i = v.len() - 1 - r.n(l.body.len());
                        v[i] = format!("{} changed", v[i]);
                    }
                }
                7 => v.insert(at, r.pick(l.sep).to_string()),
                8 => {
                    if at < v.len() {
                        v[at].push_str(if l.ext == "py" {
                            "  # noqa"
                        } else {
                            " // note"
                        });
                    }
                }
                9 => {
                    if at + 1 < v.len() {
                        v.swap(at, at + 1);
                    }
                }
                10 => {
                    if at < v.len() {
                        v[at] = format!("  {}", v[at]);
                    }
                }
                _ => {
                    let s = wrap(r.pick(l.special), block);
                    v.insert(at, s);
                }
            }
        }
        (v, if r.p(3) { 1 + r.n(5) as u8 } else { 0 })
    };
    let (o, oe) = side(r, &lines);
    let (t, te) = side(r, &lines);
    let crlf = r.p(25);
    let be = if r.p(2) { 1 + r.n(5) as u8 } else { 0 };
    let f = |v: &[String], e: u8, r: &mut Rng| text(v, crlf, trailing, e, r);
    [f(&lines, be, r), f(&o, oe, r), f(&t, te, r)]
}
fn text(v: &[String], crlf: bool, trailing: bool, odd: u8, r: &mut Rng) -> String {
    let eol = if crlf { "\r\n" } else { "\n" };
    let mut s = String::new();
    let pick = r.n(v.len());
    for (i, l) in v.iter().enumerate() {
        s.push_str(l);
        if i + 1 < v.len() || (trailing != (odd == 1)) {
            s.push_str(match odd {
                2 => {
                    if crlf {
                        "\n"
                    } else {
                        "\r\n"
                    }
                }
                3 if i == pick => {
                    if crlf {
                        "\n"
                    } else {
                        "\r\n"
                    }
                }
                4 if i == pick => "\r",
                5 if i == pick => "\r\r\n",
                _ => eol,
            });
        }
    }
    s
}

// ---- lockfiles ----
type Pkgs = BTreeMap<String, (String, String, Vec<String>)>; // key -> (version, extra, deps)
const NAMES: [&str; 8] = [
    "alpha", "beta", "delta", "gamma", "kappa", "omega", "sigma", "zeta",
];
fn lock_ops(r: &mut Rng, p: &Pkgs, root: &str, cargo: bool) -> Pkgs {
    let mut p = p.clone();
    let harsh = r.p(25);
    for _ in 0..1 + r.n(3) {
        let n = NAMES[r.n(8)].to_string();
        let keys: Vec<String> = p
            .keys()
            .filter(|k| *k != root && *k != "#hdr")
            .cloned()
            .collect();
        let some = if keys.is_empty() {
            None
        } else {
            Some(keys[r.n(keys.len())].clone())
        };
        match if harsh { r.n(9) } else { 0 } {
            0 | 1 => {
                let ver = format!("{}.{}.0", r.pick(&[&1usize, &1, &1, &2, &10, &9]), r.n(2));
                let key = if cargo {
                    format!("{n} {ver}")
                } else {
                    n.clone()
                };
                if p.contains_key(&key) {
                    continue;
                }
                let deps = if r.p(40) {
                    some.iter().cloned().collect()
                } else {
                    vec![]
                };
                p.insert(key.clone(), (ver, String::new(), deps));
                if r.p(80) {
                    let e = &mut p.get_mut(root).unwrap().2;
                    if !e.contains(&key) {
                        e.push(key);
                        e.sort();
                    }
                }
            }
            2 => {
                if let Some(k) = some {
                    p.remove(&k);
                    if r.p(70) {
                        p.get_mut(root).unwrap().2.retain(|d| *d != k);
                    }
                }
            }
            3 => {
                if let Some(k) = some {
                    let old = k.clone();
                    let mut v = p.remove(&k).unwrap();
                    v.0 = "3.1.4".into();
                    let nk = if cargo {
                        format!("{} 3.1.4", k.split(' ').next().unwrap())
                    } else {
                        k
                    };
                    p.insert(nk.clone(), v);
                    for q in p.values_mut() {
                        for d in &mut q.2 {
                            if *d == old {
                                *d = nk.clone();
                            }
                        }
                    }
                }
            }
            4 => {
                if let Some(k) = some {
                    p.get_mut(&k).unwrap().1 = format!("x{}", r.n(3));
                }
            }
            5 => {
                if let Some(k) = some {
                    {
                        let all: Vec<String> = p
                            .keys()
                            .filter(|x| **x != k && *x != root && *x != "#hdr")
                            .cloned()
                            .collect();
                        if !all.is_empty() {
                            let d = all[r.n(all.len())].clone();
                            let e = &mut p.get_mut(&k).unwrap().2;
                            if !e.contains(&d) {
                                e.push(d);
                                e.sort();
                            }
                        }
                    }
                }
            }
            6 => {
                p.get_mut(root).unwrap().1 = format!("x{}", r.n(3));
            }
            7 => {
                let e = &mut p.get_mut(root).unwrap().2;
                if !e.is_empty() {
                    let i = r.n(e.len());
                    e.remove(i);
                }
            }
            _ => {
                p.insert(
                    "#hdr".into(),
                    (format!("{}", 2 + r.n(3)), String::new(), vec![]),
                );
            }
        }
    }
    p
}
fn lock_base(r: &mut Rng, cargo: bool) -> (Pkgs, String) {
    let root = if cargo {
        "app 0.1.0".to_string()
    } else {
        String::new()
    };
    let mut p: Pkgs = BTreeMap::new();
    p.insert(root.clone(), ("0.1.0".into(), String::new(), vec![]));
    for n in NAMES {
        if r.p(35) {
            let v = "1.0.0".to_string();
            let k = if cargo { format!("{n} {v}") } else { n.into() };
            p.insert(k, (v, String::new(), vec![]));
            if r.p(80) {
                {
                    let k = if cargo {
                        format!("{n} 1.0.0")
                    } else {
                        n.into()
                    };
                    p.get_mut(&root).unwrap().2.push(k);
                }
            }
        }
    }
    (p, root)
}
fn cargo_text(p: &Pkgs, odd: u8, quirk: u8) -> String {
    let hdr = p.get("#hdr").map_or("4".into(), |h| h.0.clone());
    let mut s = format!("# This file is automatically @generated by Cargo.\n# It is not intended for manual editing.\nversion = {hdr}\n");
    for (k, (v, x, d)) in p {
        if k == "#hdr" {
            continue;
        }
        s += &format!(
            "\n[[package]]\nname = \"{}\"\nversion = \"{v}\"\n",
            k.split(' ').next().unwrap()
        );
        if !k.starts_with("app") {
            s += &format!(
                "source = \"registry+https://x{}\"\nchecksum = \"c{k}{x}\"\n",
                if quirk == 1 && x == "x1" { "2" } else { "" }
            );
        } else if !x.is_empty() {
            s += &format!("source = \"{x}\"\n");
        }
        if !d.is_empty() {
            s += "dependencies = [\n";
            let short = |e: &String| {
                let n = e.split(' ').next().unwrap();
                if p.keys()
                    .filter(|k| k.split(' ').next().unwrap() == n)
                    .count()
                    > 1
                {
                    e.clone()
                } else {
                    n.to_string()
                }
            };
            let mut d: Vec<String> = d.iter().map(short).collect();
            d.sort();
            for e in d {
                s += &format!(" \"{e}\",\n");
            }
            s += "]\n";
        }
    }
    if odd == 1 {
        s += "\n[metadata]\n\"a\" = \"b\"\n";
    }
    if odd == 2 {
        s += "\n[[patch.unused]]\nname = \"p\"\nversion = \"1.0.0\"\n";
    }
    s
}
fn npm_text(p: &Pkgs, legacy: bool, indent: &str, inline: bool) -> String {
    use serde_json::json;
    let lv: u64 = p
        .get("#hdr")
        .map_or(3, |h| h.0.trim_end_matches(".0").parse().unwrap_or(9));
    let mut pk = String::new();
    let mut dep = String::new();
    let depmap = |d: &[String]| -> String {
        let m: Vec<String> = d
            .iter()
            .map(|e| format!("{}: {}", json!(e), json!("^1.0.0")))
            .collect();
        format!("{{{}}}", m.join(","))
    };
    for (k, (v, x, d)) in p {
        if k == "#hdr" {
            continue;
        }
        let mut f = vec![];
        if k.is_empty() {
            f.push("\"name\":\"app\"".to_string());
        }
        f.push(format!("\"version\":{}", json!(v)));
        if !x.is_empty() {
            f.push(format!("\"integrity\":{}", json!(x)));
        }
        if !d.is_empty() {
            f.push(format!("\"dependencies\":{}", depmap(d)));
        }
        if !pk.is_empty() {
            pk.push(',');
        }
        pk += &format!(
            "{}:{{{}}}",
            json!(if k.is_empty() {
                String::new()
            } else {
                format!("node_modules/{k}")
            }),
            f.join(",")
        );
        if !k.is_empty() {
            if !dep.is_empty() {
                dep.push(',');
            }
            dep += &format!("{}:{{\"version\":{}}}", json!(k), json!(format!("{v}{x}")));
        }
    }
    let raw = format!("{{\"name\":\"app\",\"version\":\"0.1.0\",\"lockfileVersion\":{lv},\"requires\":true,\"packages\":{{{pk}}}{}}}", if legacy { format!(",\"dependencies\":{{{dep}}}") } else { String::new() });
    pretty(&raw, indent, inline)
}
/// Reindents compact JSON, keeping key order.
fn pretty(raw: &str, indent: &str, inline: bool) -> String {
    let (mut out, mut depth, mut instr, mut prev) = (String::new(), 0usize, false, ' ');
    let ch: Vec<char> = raw.chars().collect();
    let mut arr = 0;
    for (i, &c) in ch.iter().enumerate() {
        if instr {
            out.push(c);
            if c == '"' && prev != '\\' {
                instr = false;
            }
            prev = c;
            continue;
        }
        match c {
            '"' => {
                instr = true;
                out.push(c);
            }
            '{' | '[' => {
                out.push(c);
                if c == '[' && inline {
                    arr += 1;
                } else if !matches!(ch[i + 1], '}' | ']') {
                    depth += 1;
                    out.push('\n');
                    out += &indent.repeat(depth);
                }
            }
            '}' | ']' => {
                if c == ']' && inline {
                    arr -= 1;
                } else if !matches!(prev, '{' | '[') {
                    depth -= 1;
                    out.push('\n');
                    out += &indent.repeat(depth);
                }
                out.push(c);
            }
            ',' => {
                out.push(c);
                if arr > 0 {
                    out.push(' ')
                } else {
                    out.push('\n');
                    out += &indent.repeat(depth);
                }
            }
            ':' => out += ": ",
            ' ' => {}
            _ => out.push(c),
        }
        prev = c;
    }
    out + "\n"
}
fn yarn_text(p: &Pkgs) -> String {
    let mut s =
        "# THIS IS AN AUTOGENERATED FILE. DO NOT EDIT THIS FILE DIRECTLY.\n# yarn lockfile v1\n\n"
            .to_string();
    for (k, (v, x, d)) in p {
        if k.is_empty() || k == "#hdr" {
            continue;
        }
        let head = if x == "x1" {
            format!("{k}@^1.0.0, {k}@^{v}")
        } else {
            format!("{k}@^{v}")
        };
        s += &format!("\n{head}:\n  version \"{v}{x}\"\n  resolved \"https://r/{k}\"\n");
        if !d.is_empty() {
            s += "  dependencies:\n";
            for e in d {
                s += &format!("    {e} \"^1.0.0\"\n");
            }
        }
    }
    s
}
fn toml_text(p: &Pkgs, r: &mut Rng, notes: bool) -> String {
    let mut s = String::new();
    for (k, (v, x, d)) in p {
        if k == "#hdr" {
            continue;
        }
        let k = if k.is_empty() { "package" } else { k };
        if notes && r.p(30) {
            s += &format!("# note {} on {k}\n", r.n(4));
        }
        s += &format!(
            "[{k}]\nversion = \"{v}\"{}\n",
            if notes && r.p(10) {
                format!(" # pin{}", r.n(3))
            } else {
                String::new()
            }
        );
        if !x.is_empty() {
            s += &format!("extra = \"{x}\"\n");
        }
        for e in d {
            s += &format!("{e} = {{ version = \"1\", features = [\"f\"] }}\n");
        }
        s += "\n";
    }
    s
}

type Doc = Vec<(String, Vec<(String, String)>)>;
fn doc_text(d: &Doc, toml: bool) -> String {
    if toml {
        return d
            .iter()
            .map(|(s, e)| {
                format!(
                    "[{s}]\n{}\n",
                    e.iter()
                        .map(|(k, v)| format!(
                            "{} = {}\n",
                            if k.chars().all(|c| c.is_alphanumeric() || c == '-') {
                                k.clone()
                            } else {
                                format!("{k:?}")
                            },
                            v
                        ))
                        .collect::<String>()
                )
            })
            .collect();
    }
    let raw: Vec<String> = d
        .iter()
        .map(|(s, e)| {
            format!(
                "{s:?}:{{{}}}",
                e.iter()
                    .map(|(k, v)| format!("{k:?}:{v}"))
                    .collect::<Vec<_>>()
                    .join(",")
            )
        })
        .collect();
    pretty(&format!("{{{}}}", raw.join(",")), "  ", false)
}
fn gen_doc(r: &mut Rng, toml: bool) -> [Doc; 3] {
    let secs: &[&str] = if toml {
        &[
            "package",
            "features",
            "dependencies",
            "dev-dependencies",
            "profile",
        ]
    } else {
        &[
            "scripts",
            "exports",
            "dependencies",
            "devDependencies",
            "moduleNameMapper",
            "engines",
        ]
    };
    let keys = [
        "alpha", "beta", "delta", "gamma", "lint", "build", "version", "./*", "omega", "zeta",
    ];
    let val = |r: &mut Rng| -> String {
        match r.n(6) {
            0 => format!("{:?}", format!("run {}", keys[r.n(keys.len())])),
            1 => format!("[{:?}, \"x\"]", keys[r.n(keys.len())]),
            _ => format!("\"{}.{}\"", r.n(4), r.n(4)),
        }
    };
    let base: Doc = secs
        .iter()
        .map(|s| {
            let mut e = vec![];
            for k in keys {
                if r.p(35) {
                    e.push((k.to_string(), val(r)));
                }
            }
            (s.to_string(), e)
        })
        .collect();
    let side = |r: &mut Rng| {
        let mut d = base.clone();
        for _ in 0..1 + r.n(2) {
            if r.p(8) {
                let n = format!("new{}", r.n(3));
                if !d.iter().any(|x| x.0 == n) {
                    let at = if r.p(60) { d.len() } else { r.n(d.len()) };
                    d.insert(at, (n, vec![("k".into(), val(r))]));
                }
                continue;
            }
            let i = r.n(d.len());
            let e = &mut d[i].1;
            let k = keys[r.n(keys.len())].to_string();
            match r.n(8) {
                0 => {
                    if !e.is_empty() {
                        let i = r.n(e.len());
                        e.remove(i);
                    }
                }
                1 => {
                    if !e.is_empty() {
                        let i = r.n(e.len());
                        e[i].1 = val(r);
                    }
                }
                2 => {
                    if e.len() > 1 {
                        let i = r.n(e.len() - 1);
                        e.swap(i, i + 1);
                    }
                }
                _ => {
                    if !e.iter().any(|x| x.0 == k) {
                        let at = if r.p(60) { e.len() } else { r.n(e.len() + 1) };
                        e.insert(at, (k, val(r)));
                    }
                }
            }
        }
        d
    };
    let (o, t) = (side(r), side(r));
    [base.clone(), o, t]
}
/// Independent check of the "one side names what the other touched" rule.
fn doc_dependent([b, o, t]: &[Doc; 3]) -> Option<String> {
    let f = |d: &Doc| -> BTreeMap<(String, String), String> {
        d.iter()
            .flat_map(|(s, e)| {
                e.iter()
                    .map(move |(k, v)| ((s.clone(), k.clone()), v.clone()))
            })
            .collect()
    };
    let (b, o, t) = (f(b), f(o), f(t));
    let ch = |x: &BTreeMap<(String, String), String>,
              y: &BTreeMap<(String, String), String>|
     -> Vec<(String, String)> {
        b.keys()
            .chain(x.keys())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .filter(|k| x.get(k) != b.get(k) && x.get(k) != y.get(k))
            .map(|k| (k.1.clone(), x.get(k).cloned().unwrap_or_default()))
            .collect()
    };
    let (co, ct) = (ch(&o, &t), ch(&t, &o));
    // The same key inside two different new blocks says nothing about either.
    let new_section = |k: &String, side: &BTreeMap<(String, String), String>| {
        side.keys()
            .filter(|x| x.1 == *k && !b.contains_key(x))
            .all(|x| x.0.starts_with("new"))
    };
    for (k, v) in &co {
        for (l, w) in &ct {
            if k == l && k != "k" && !(new_section(k, &o) && new_section(l, &t)) {
                return Some(format!("both touched an entry named {k}"));
            }
            if v.contains(l.as_str()) && l.len() > 1 {
                return Some(format!("ours names {l}"));
            }
            if w.contains(k.as_str()) && k.len() > 1 {
                return Some(format!("theirs names {k}"));
            }
        }
    }
    None
}
/// Ordered maps: the relative order of two keys that only one side each added is unknowable.
fn doc_order_guess([b, o, t]: &[Doc; 3], m: &str, pkg: bool) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(m).unwrap();
    let _ = v;
    for (s, e) in b {
        let g = |d: &Doc| {
            d.iter()
                .find(|x| x.0 == *s)
                .map(|x| x.1.iter().map(|y| y.0.clone()).collect::<Vec<_>>())
                .unwrap_or_default()
        };
        if pkg
            && matches!(
                s.as_str(),
                "scripts" | "dependencies" | "devDependencies" | "engines"
            )
        {
            continue;
        }
        let bk: Vec<String> = e.iter().map(|y| y.0.clone()).collect();
        let (ok, tk) = (g(o), g(t));
        let slot = |side: &Vec<String>, other: &Vec<String>| -> BTreeSet<Option<String>> {
            let mut prev = None;
            let mut out = BTreeSet::new();
            for k in side {
                if bk.contains(k) && other.contains(k) || (other.contains(k)) {
                    prev = Some(k.clone())
                } else if !bk.contains(k) {
                    out.insert(prev.clone());
                }
            }
            out
        };
        if slot(&ok, &tk)
            .intersection(&slot(&tk, &ok))
            .next()
            .is_some()
        {
            return Some(format!("order guessed in {s}"));
        }
    }
    None
}

// ---- separate and appended functions ----
#[derive(Clone)]
struct Fun {
    name: String,
    sig: String,
    body: Vec<String>,
}
fn fun_text(
    py: bool,
    imports: &[String],
    fs: &[Fun],
    tail: &[&str],
) -> (String, Vec<(String, usize, usize)>) {
    let mut l: Vec<String> = imports.to_vec();
    l.push(String::new());
    let mut sy = vec![];
    for f in fs {
        let a = l.len();
        match f.body.as_slice() {
            [only] if !py => l.push(format!("{} {} }}", f.sig, only.trim())),
            body => {
                l.push(f.sig.clone());
                l.extend(body.iter().cloned());
                l.extend((!py).then(|| "}".to_string()));
            }
        }
        sy.push((f.name.clone(), a, l.len() - 1));
        l.push(String::new());
    }
    l.extend(tail.iter().map(|s| s.to_string()));
    (l.join("\n") + "\n", sy)
}
struct FunCase {
    sides: [String; 3],
    symbols: Vec<(String, usize, usize)>,
    linked: Option<String>,
    tail: Vec<&'static str>,
}
fn gen_funs(r: &mut Rng, py: bool) -> FunCase {
    let names = ["load", "save", "parse", "render", "check"];
    let newn = ["fetch", "store", "merge", "split"];
    let sig = |n: &str, p: &str| {
        if py {
            format!("def {n}({p}):")
        } else {
            format!("export function {n}({p}) {{")
        }
    };
    let ind = if py { "    " } else { "  " };
    // What the second import brings in; some function bodies use it.
    let second = if py { "sys" } else { "bee" };
    let line = |r: &mut Rng, calls: usize| {
        if r.p(calls) {
            format!(
                "{ind}{}({})",
                if r.p(80) { names[r.n(5)] } else { newn[r.n(4)] },
                r.n(9)
            )
        } else if r.p(8) {
            format!("{ind}{second}.v{}()", r.n(9))
        } else {
            format!("{ind}v{} = {}", r.n(9), r.n(99))
        }
    };
    let k = 2 + r.n(4);
    let base: Vec<Fun> = names[..k]
        .iter()
        .map(|n| Fun {
            name: n.to_string(),
            sig: sig(n, "a"),
            body: (0..1 + r.n(5)).map(|_| line(r, 12)).collect(),
        })
        .collect();
    let imps: Vec<String> = (if py {
        ["import os", "import sys"]
    } else {
        ["import a from 'a';", "import bee from 'b';"]
    })
    .map(String::from)
    .to_vec();
    let tail: Vec<&'static str> = match r.n(3) {
        0 => vec![],
        1 => {
            if py {
                vec!["if __name__ == \"__main__\":", "    load(1)"]
            } else {
                vec!["load(1);"]
            }
        }
        _ => vec!["# end", "V = 1"],
    };
    let side = |r: &mut Rng| -> (String, BTreeSet<String>, String) {
        let mut f = base.clone();
        let mut im = imps.clone();
        let mut touched = BTreeSet::new();
        let mut extra = String::new();
        for _ in 0..1 + r.n(2) {
            let i = r.n(f.len());
            match r.n(13) {
                12 => {
                    if im.iter().any(|line| line.contains(second)) {
                        im.retain(|line| !line.contains(second));
                        touched.insert(second.into());
                    }
                }
                0..=4 => {
                    let j = r.n(f[i].body.len());
                    f[i].body[j] = line(r, 25);
                    touched.insert(f[i].name.clone());
                }
                5 => {
                    let j = r.n(f[i].body.len() + 1);
                    let l = line(r, 25);
                    f[i].body.insert(j, l);
                    touched.insert(f[i].name.clone());
                }
                6 => {
                    f[i].sig = sig(&f[i].name, "a, b");
                    touched.insert(f[i].name.clone());
                }
                7 => {
                    if f.len() > 1 {
                        touched.insert(f[i].name.clone());
                        f.remove(i);
                    }
                }
                8 => {
                    let l = if py {
                        "import re"
                    } else {
                        "import c from 'c';"
                    };
                    let at = r.n(im.len() + 1);
                    im.insert(at, l.into());
                    extra += l;
                }
                _ => {
                    let n = newn[r.n(4)];
                    if !f.iter().any(|x| x.name == n) {
                        f.push(Fun {
                            name: n.into(),
                            sig: sig(n, "a"),
                            body: (0..1 + r.n(3)).map(|_| line(r, 20)).collect(),
                        });
                        touched.insert(n.into());
                    }
                }
            }
        }
        touched.retain(|n| {
            let g = |v: &[Fun]| {
                v.iter()
                    .find(|x| x.name == *n)
                    .map(|x| (x.sig.clone(), x.body.clone()))
            };
            n == second || g(&f) != g(&base)
        });
        let code: String = f
            .iter()
            .filter(|x| touched.contains(&x.name))
            .map(|x| x.body.join("\n") + "\n")
            .collect::<String>()
            + &extra;
        (fun_text(py, &im, &f, &tail).0, touched, code)
    };
    let (o, on, oc) = side(r);
    let (t, tn, tc) = side(r);
    let hit = |code: &str, n: &BTreeSet<String>| {
        n.iter()
            .find(|n| code.contains(&format!("{n}(")) || code.contains(&format!("{n}.")))
            .cloned()
    };
    let linked = hit(&oc, &tn)
        .map(|n| format!("ours calls {n}, which theirs changed"))
        .or(hit(&tc, &on).map(|n| format!("theirs calls {n}, which ours changed")))
        .or(on
            .intersection(&tn)
            .find(|n| *n != second)
            .map(|n| format!("both touched {n}")));
    let (b, symbols) = fun_text(py, &imps, &base, &tail);
    FunCase {
        sides: [b, o, t],
        symbols,
        linked,
        tail,
    }
}

// ---- what names refer to ----
/// One import line, the names it brings in with where each comes from, and the
/// name its own path starts with. `*` stands for names the line does not say.
type Import = (
    &'static str,
    &'static [(&'static str, &'static str)],
    Option<&'static str>,
);

/// A language of the `names` kinds. The imports are written out by hand, so
/// that nothing here depends on how the resolver reads one.
struct NameLang {
    path: &'static str,
    imports: &'static [Import],
    /// Whether functions here nest, and methods sit in a class.
    nests: bool,
    class: bool,
}

const PY_NAMES: NameLang = NameLang {
    path: "a.py",
    nests: true,
    class: true,
    imports: &[
        ("import os", &[("os", "os")], None),
        ("import json", &[("json", "json")], None),
        ("import json.tool", &[("json", "json")], None),
        ("from ujson import x as json", &[("json", "ujson.x")], None),
        ("from json import dumps", &[("dumps", "json.dumps")], None),
        (
            "from marshal import dumps",
            &[("dumps", "marshal.dumps")],
            None,
        ),
        ("import marshal as dumps", &[("dumps", "marshal")], None),
        ("from gzip import open", &[("open", "gzip.open")], None),
        (
            "from io import open, StringIO",
            &[("open", "io.open"), ("StringIO", "io.StringIO")],
            None,
        ),
        ("from gzip import *", &[("*", "gzip")], None),
        ("from .fast import loads", &[("loads", "fast.loads")], None),
        ("import re", &[("re", "re")], None),
    ],
};
const TS_NAMES: NameLang = NameLang {
    path: "a.ts",
    nests: true,
    class: true,
    imports: &[
        ("import os from 'os';", &[("os", "os")], None),
        (
            "import { parse } from 'json5';",
            &[("parse", "json5.parse")],
            None,
        ),
        (
            "import parse from './parse';",
            &[("parse", "./parse")],
            None,
        ),
        (
            "import * as parse from 'acorn';",
            &[("parse", "acorn.*")],
            None,
        ),
        (
            "import { request as fetch } from 'undici';",
            &[("fetch", "undici.request")],
            None,
        ),
        (
            "import fetch, { Headers } from 'node-fetch';",
            &[("fetch", "node-fetch"), ("Headers", "node-fetch.Headers")],
            None,
        ),
        (
            "import type { Headers } from './types';",
            &[("Headers", "./types.Headers")],
            None,
        ),
        ("import json from './json';", &[("json", "./json")], None),
        (
            "import { type json } from 'body-parser';",
            &[("json", "body-parser.json")],
            None,
        ),
        (
            "import { a, b as c } from 'x';",
            &[("a", "x.a"), ("c", "x.b")],
            None,
        ),
    ],
};
const RS_NAMES: NameLang = NameLang {
    path: "a.rs",
    nests: true,
    class: false,
    imports: &[
        ("use std::fs;", &[("fs", "std::fs")], Some("std")),
        (
            "use serde_json::json;",
            &[("json", "serde_json::json")],
            Some("serde_json"),
        ),
        ("use crate::json;", &[("json", "crate::json")], None),
        (
            "use json::parse;",
            &[("parse", "json::parse")],
            Some("json"),
        ),
        (
            "use a::{x as drop, parse};",
            &[("drop", "a::x"), ("parse", "a::parse")],
            Some("a"),
        ),
        ("use b::drop;", &[("drop", "b::drop")], Some("b")),
        ("use a::*;", &[("*", "a")], Some("a")),
        (
            "use a::{b, c::*};",
            &[("b", "a::b"), ("*", "a::c")],
            Some("a"),
        ),
        (
            "use c::json::{self, load};",
            &[("json", "c::json"), ("load", "c::json::load")],
            Some("c"),
        ),
        (
            "use std::io::{Read, Write as W};",
            &[("Read", "std::io::Read"), ("W", "std::io::Write")],
            Some("std"),
        ),
    ],
};
const GO_NAMES: NameLang = NameLang {
    path: "a.go",
    nests: false,
    class: false,
    imports: &[
        ("\"os\"", &[("os", "os")], None),
        ("\"os/exec\"", &[("exec", "os/exec")], None),
        ("\"crypto/rand\"", &[("rand", "crypto/rand")], None),
        ("\"math/rand\"", &[("rand", "math/rand")], None),
        ("\"math/rand/v2\"", &[("rand", "math/rand/v2")], None),
        ("copy \"x/fast\"", &[("copy", "x/fast")], None),
        ("\"x/go-copy\"", &[("copy", "x/go-copy")], None),
        (". \"x/dot\"", &[("*", "x/dot")], None),
        ("\"encoding/json\"", &[("json", "encoding/json")], None),
        ("json \"x/json\"", &[("json", "x/json")], None),
    ],
};

/// A function, with one declared inside it, or a class with its methods.
#[derive(Clone)]
struct Unit {
    name: &'static str,
    body: Vec<String>,
    inner: Vec<(&'static str, Vec<String>)>,
    class: bool,
}

/// The file, and where DevMap would find its symbols.
fn unit_text(
    l: &NameLang,
    imports: &[String],
    units: &[Unit],
    block: bool,
    above: bool,
) -> (String, Vec<Function>) {
    let mut lines: Vec<String> = vec![];
    let py = l.path.ends_with("py");
    let go = l.path.ends_with("go");
    if go {
        lines.extend(["package a".into(), String::new()]);
    }
    if above {
        lines.push(if py { "# group" } else { "// group" }.into());
    }
    if block {
        lines.push("import (".into());
    }
    lines.extend(imports.iter().map(|import| match (go, block) {
        (true, true) => format!("\t{import}"),
        (true, false) => format!("import {import}"),
        _ => import.clone(),
    }));
    if block {
        lines.push(")".into());
    }
    let open = |name: &str, class: bool, method: bool| match l.path {
        "a.py" if class => format!("class {name}:"),
        "a.py" => format!("def {name}(p):"),
        "a.ts" if class => format!("export class {name} {{"),
        "a.ts" if method => format!("{name}(p) {{"),
        "a.ts" => format!("function {name}(p) {{"),
        "a.rs" => format!("fn {name}(p: u8) -> u8 {{"),
        _ => format!("func {name}(p int) int {{"),
    };
    let mut symbols = vec![];
    for unit in units {
        lines.push(String::new());
        let first = lines.len();
        lines.push(open(unit.name, unit.class, false));
        let at = symbols.len();
        for (name, body) in &unit.inner {
            let first = lines.len();
            lines.push(format!("    {}", open(name, false, unit.class)));
            lines.extend(body.iter().map(|line| format!("        {line}")));
            lines.extend((!py).then(|| "    }".into()));
            symbols.push((name.to_string(), first, lines.len() - 1));
        }
        lines.extend(unit.body.iter().map(|line| format!("    {line}")));
        lines.extend((!py).then(|| "}".into()));
        let kind = if unit.class { "Class " } else { "" };
        symbols.insert(at, (format!("{kind}{}", unit.name), first, lines.len() - 1));
    }
    (lines.join("\n") + "\n", symbols)
}

/// Two sides of a file that import and use names without seeing each other.
fn gen_names(r: &mut Rng, l: &NameLang) -> ([String; 3], Vec<Function>) {
    let mut words: Vec<&str> = l
        .imports
        .iter()
        .flat_map(|i| i.1)
        .map(|(name, _)| *name)
        .collect();
    words.retain(|name| *name != "*");
    let units = ["outer", "helper", "free", "last"];
    let line = |r: &mut Rng, uses: usize| {
        let name = match r.n(100) {
            n if n >= uses => return format!("v{} = {}", r.n(9), r.n(99)),
            n if n % 3 == 0 && l.class => "Job",
            n if n % 3 == 1 => r.pick(&units),
            _ => r.pick(&words),
        };
        format!("{name}({})", r.n(9))
    };
    let body = |r: &mut Rng, n: usize| (0..1 + r.n(n)).map(|_| line(r, 15)).collect::<Vec<_>>();
    let mut base: Vec<Unit> = units
        .iter()
        .map(|name| Unit {
            name,
            body: body(r, 3),
            inner: if l.nests && (*name == "outer" || r.p(20)) {
                ["inner", "deep"].map(|name| (name, body(r, 2))).to_vec()
            } else {
                vec![]
            },
            class: false,
        })
        .collect();
    if l.class {
        let inner = ["run", "stop"].map(|name| (name, body(r, 2))).to_vec();
        base.insert(
            r.n(4),
            Unit {
                name: "Job",
                body: vec![],
                inner,
                class: true,
            },
        );
    }
    let mut imports = vec![l.imports[0].0.to_string()];
    if r.p(40) {
        imports.push(l.imports[1 + r.n(l.imports.len() - 1)].0.into());
    }
    // Only a sorted group is sorted again, and a line right above it is about its
    // first import.
    if r.p(50) {
        imports.sort();
    }
    let above = r.p(30);
    let block = l.path.ends_with("go") && r.p(60);
    let side = |r: &mut Rng| {
        let (mut imports, mut units) = (imports.clone(), base.clone());
        for _ in 0..1 + r.n(3) {
            let mut change = |r: &mut Rng, new: String| {
                let at = r.n(units.len());
                let unit = &mut units[at];
                let part = r.n(unit.inner.len() + !unit.class as usize);
                let body = match unit.inner.get_mut(part) {
                    Some((_, body)) => body,
                    None => &mut unit.body,
                };
                let at = r.n(body.len() + 1);
                if at < body.len() {
                    body[at] = new;
                } else {
                    body.push(new);
                }
            };
            match r.n(10) {
                0..=4 => {
                    let (text, binds, _) = l.imports[r.n(l.imports.len())];
                    if !imports.iter().any(|import| import == text) {
                        let at = if r.p(80) {
                            imports.len()
                        } else {
                            r.n(imports.len() + 1)
                        };
                        imports.insert(at, text.into());
                        if r.p(60) {
                            let name = binds[r.n(binds.len())].0.replace('*', "open");
                            let new = format!("{name}({})", r.n(9));
                            change(r, new);
                        }
                    }
                }
                5..=7 => {
                    let new = line(r, 50);
                    change(r, new);
                }
                8 => {
                    let name = *r.pick(&[&"open", &"parse", &"dumps", &"rand", &"fresh"]);
                    if !units.iter().any(|unit| unit.name == name) {
                        let body = (0..1 + r.n(2)).map(|_| line(r, 30)).collect();
                        units.push(Unit {
                            name,
                            body,
                            inner: vec![],
                            class: false,
                        });
                    }
                }
                _ => {
                    if imports.len() > 1 {
                        imports.remove(1);
                    }
                }
            }
        }
        unit_text(l, &imports, &units, block, above).0
    };
    let sides = [side(r), side(r)];
    let (base, symbols) = unit_text(l, &imports, &base, block, above);
    let [ours, theirs] = sides;
    ([base, ours, theirs], symbols)
}

/// What a file's names stand for, read from its text.
struct Meaning<'a> {
    /// Every import, in order.
    imports: Vec<&'a Import>,
    /// Functions, methods as `Class.method`, and classes, with their text.
    units: BTreeMap<String, String>,
}

impl<'a> Meaning<'a> {
    fn read(l: &'a NameLang, text: &str) -> Self {
        let mut meaning = Meaning {
            imports: vec![],
            units: BTreeMap::new(),
        };
        let (mut unit, mut method) = (String::new(), String::new());
        for line in text.lines() {
            let same = |i: &&Import| {
                line.trim() == i.0 || line == format!("import {}", i.0) && l.path.ends_with("go")
            };
            if let Some(import) = l.imports.iter().find(same) {
                meaning.imports.push(import);
                continue;
            }
            let declared = || -> String {
                let head = line.split(['(', ':', '{']).next().unwrap_or("").trim();
                head.rsplit(' ').next().unwrap_or("").to_string()
            };
            let indent = line.len() - line.trim_start().len();
            let opens = line.ends_with(['{', ':']);
            if indent == 0 && opens {
                unit = declared();
                method.clear();
            } else if indent == 0 && line != "}" {
                unit.clear();
            } else if indent == 4 && opens && unit == "Job" {
                method = format!("Job.{}", declared());
            }
            for name in [&unit, &method] {
                if !name.is_empty() {
                    let text = meaning.units.entry(name.clone()).or_default();
                    text.push_str(line);
                    text.push('\n');
                }
            }
        }
        meaning
    }

    /// Where `name` comes from: a function by its text and what that imports, or
    /// the last import of it, or else whatever the unnamed imports hold.
    fn of(&self, name: &str) -> String {
        match self.units.get(name) {
            Some(text) => {
                let imported = used(text).into_iter().filter(|word| *word != name);
                let imported = imported.map(|word| self.imported(word)).collect::<Vec<_>>();
                format!("{text}{imported:?}")
            }
            None => self.imported(name),
        }
    }

    fn imported(&self, name: &str) -> String {
        let from = |wanted: &str| -> Vec<&str> {
            let binds = self.imports.iter().flat_map(|import| import.1);
            binds
                .filter(|(name, _)| *name == wanted)
                .map(|(_, from)| *from)
                .collect()
        };
        match from(name).last() {
            Some(from) => from.to_string(),
            None => format!("not named, {:?}", from("*").iter().collect::<BTreeSet<_>>()),
        }
    }
}

/// The names called in `text`.
fn used(text: &str) -> BTreeSet<&str> {
    text.lines()
        .filter(|line| !line.ends_with(['{', ':']))
        .filter_map(|line| line.trim().split_once('('))
        .map(|(name, _)| name)
        .collect()
}

/// Whether everything a side wrote still means in the merged file what it meant
/// in that side's version.
fn meaning_changed(l: &NameLang, [base, ours, theirs, merged]: [&str; 4]) -> Option<String> {
    let [base, ours, theirs, merged] = [base, ours, theirs, merged].map(|t| Meaning::read(l, t));
    for (who, side) in [("ours", &ours), ("theirs", &theirs)] {
        for (unit, text) in &side.units {
            // A class is its methods; each is looked at by itself.
            if unit == "Job" || base.units.get(unit) == Some(text) {
                continue;
            }
            for name in used(text) {
                if side.of(name) != merged.of(name) {
                    return Some(format!(
                        "a name {who} uses means something else, named {name}"
                    ));
                }
            }
        }
        // What the file offers to others, and what its imports start from.
        for import in &side.imports {
            if base.imports.iter().any(|known| known.0 == import.0) {
                continue;
            }
            let binds = import
                .1
                .iter()
                .map(|(name, _)| *name)
                .filter(|name| *name != "*");
            for name in binds.chain(import.2) {
                if side.imported(name) != merged.imported(name) {
                    return Some(format!(
                        "a name {who} imports comes from elsewhere, named {name}"
                    ));
                }
            }
        }
    }
    let twice = |file: &Meaning| -> BTreeSet<&str> {
        let mut seen = BTreeMap::<&str, BTreeSet<&str>>::new();
        for (name, _) in file
            .imports
            .iter()
            .flat_map(|i| i.1.iter().map(move |b| (b.0, i)))
        {
            let lines = file
                .imports
                .iter()
                .filter(|i| i.1.iter().any(|b| b.0 == name && name != "*"));
            seen.entry(name).or_default().extend(lines.map(|i| i.0));
        }
        seen.into_iter()
            .filter(|(_, lines)| lines.len() > 1)
            .map(|(name, _)| name)
            .collect()
    };
    let known: BTreeSet<&str> = twice(&ours).union(&twice(&theirs)).copied().collect();
    let new = twice(&merged)
        .difference(&known)
        .next()
        .map(|name| name.to_string());
    new.map(|name| format!("a name each side imports once is imported twice, named {name}"))
}

/// One key or table: where it is, its value, the comments that belong to it.
#[derive(Clone, PartialEq, Debug)]
struct Keyed {
    table: String,
    key: String,
    value: String,
    notes: Vec<String>,
}

/// Reads the JSON and TOML that this generator writes, one entry per line, without
/// the parsers the product uses.
fn scan(text: &str, toml: bool) -> Vec<Keyed> {
    let mut out: Vec<Keyed> = Vec::new();
    let mut notes = Vec::new();
    let mut table = String::new();
    // JSON: the open objects, each with the indentation of its key.
    let mut open: Vec<(usize, String)> = Vec::new();
    let mut array: Option<usize> = None;
    for line in text.lines() {
        let depth = line.len() - line.trim_start().len();
        let line = line.trim();
        if toml {
            let (line, note) = match line.find('#') {
                Some(at) => (line[..at].trim(), Some(line[at..].to_string())),
                None => (line, None),
            };
            if line.is_empty() {
                notes.extend(note);
                continue;
            }
            let (key, value) = match line.split_once(" = ") {
                Some((key, value)) => (key.to_string(), value.to_string()),
                None => {
                    table = line.to_string();
                    (String::new(), String::new())
                }
            };
            notes.extend(note);
            out.push(Keyed {
                table: table.clone(),
                key,
                value,
                notes: std::mem::take(&mut notes),
            });
            continue;
        }
        let line = line.trim_end_matches(',');
        if let Some(at) = array {
            out.last_mut().unwrap().value += line;
            if depth == at && line == "]" {
                array = None;
            }
            continue;
        }
        let Some((key, value)) = line.split_once("\": ") else {
            continue;
        };
        open.retain(|(at, _)| *at < depth);
        let table = open.iter().map(|(_, key)| key.as_str()).collect::<Vec<_>>();
        out.push(Keyed {
            table: table.join("/"),
            key: key.to_string(),
            value: value.trim_end_matches("{}").trim_end_matches('{').into(),
            notes: Vec::new(),
        });
        if value == "{" {
            open.push((depth, key.to_string()));
        }
        if value == "[" {
            array = Some(depth);
        }
    }
    if !notes.is_empty() {
        out.push(Keyed {
            table: "the end".into(),
            key: String::new(),
            value: String::new(),
            notes,
        });
    }
    out
}

/// Compares a merged JSON or TOML file with a merge made here, entry by entry.
/// Returns the group a wrong one falls in. `strict` adds the rules for files that
/// are not lockfiles.
fn keyed_ok(sides: [&str; 4], toml: bool, strict: bool) -> Option<&'static str> {
    let all = sides.map(|side| scan(side, toml));
    let place = |e: &Keyed| (e.table.clone(), e.key.clone());
    let index = all.each_ref().map(|entries| {
        let at = entries.iter().enumerate().map(|(at, e)| (place(e), at));
        at.collect::<BTreeMap<_, _>>()
    });
    if (0..4).any(|side| index[side].len() != all[side].len()) {
        return Some("a key or table is written twice");
    }
    let places: BTreeSet<_> = index.iter().flat_map(|side| side.keys()).collect();
    // What a three-way merge of one property gives; `Err` for a conflict.
    fn want<T: PartialEq>([b, o, t]: [T; 3]) -> Result<T, ()> {
        if o == t || t == b {
            Ok(o)
        } else if o == b {
            Ok(t)
        } else {
            Err(())
        }
    }
    for &at in &places {
        let [b, o, t, m] = [0, 1, 2, 3].map(|side| index[side].get(at).map(|&i| &all[side][i]));
        let value = |e: Option<&Keyed>| e.map(|e| e.value.clone());
        // A table a side removed stays while the other adds to it.
        let table = [b, o, t]
            .iter()
            .any(|e| e.is_some_and(|e| e.value.is_empty()));
        match want([value(b), value(o), value(t)]) {
            Err(()) => return Some("WRONG: both sides changed one value differently"),
            Ok(want) if want != value(m) && !(table && m.is_some()) => {
                return Some("WRONG: a value is not the one a side gave it")
            }
            _ => {}
        }
        let notes = |e: Option<&Keyed>| e.map(|e| e.notes.clone()).unwrap_or_default();
        match want([notes(b), notes(o), notes(t)]) {
            Err(()) => return Some("WRONG: both sides edited one entry's comments differently"),
            Ok(want) if want != notes(m) => {
                return Some("WRONG: a comment is not on the entry it was written for")
            }
            _ => {}
        }
    }
    // Two entries of one table, and two tables, keep the order they had or the one
    // a side gave them.
    for (at, x) in all[3].iter().enumerate() {
        for y in &all[3][at + 1..] {
            if x.table != y.table && !(toml && x.key.is_empty() && y.key.is_empty()) {
                continue;
            }
            let order = [0, 1, 2].map(|side| {
                let at = |e| index[side].get(&place(e));
                at(x).zip(at(y)).map(|(x, y)| x < y)
            });
            let want = match order {
                [_, None, side] | [_, side, None] => side,
                [b, o, t] => want([b, o, t]).unwrap_or(None),
            };
            if want == Some(false) {
                return Some("WRONG: the order is neither side's");
            }
        }
    }
    if !strict {
        return None;
    }

    let edits = [1, 2].map(|side| -> Option<Vec<&Keyed>> {
        let kept: Vec<_> = all[side]
            .iter()
            .map(place)
            .filter(|p| index[0].contains_key(p))
            .collect();
        let had: Vec<_> = all[0].iter().map(place).collect();
        let touched = all[side]
            .iter()
            .filter(|e| index[0].get(&place(e)).is_none_or(|&at| all[0][at] != **e));
        (kept == had).then(|| touched.collect())
    });
    let [Some(ours), Some(theirs)] = &edits else {
        return Some("REFUSE: a side removed, renamed or moved an entry");
    };
    if ours
        .iter()
        .any(|o| theirs.iter().any(|t| place(o) == place(t)))
    {
        return Some("REFUSE: both sides touched one entry");
    }
    let was = |e: &Keyed| index[0].get(&place(e)).map(|&at| all[0][at].notes.clone());
    let comments = |e: &Keyed| was(e).unwrap_or_default() != e.notes;
    let near = |o: &Keyed, t: &Keyed| (comments(o) || comments(t)) && o.table == t.table;
    if ours.iter().any(|o| theirs.iter().any(|t| near(o, t))) {
        return Some("REFUSE: a side edited a comment in a table the other touched");
    }
    None
}

/// A merged `yarn.lock` is `base` plus the entries only one side added.
fn yarn_ok(sides: [&str; 4]) -> Option<&'static str> {
    let [b, o, t, m] = sides.map(|side| {
        let entries = side
            .trim_end()
            .split("\n\n")
            .flat_map(|e| e.split("\r\n\r\n"));
        entries
            .map(|e| e.trim().to_string())
            .collect::<BTreeSet<_>>()
    });
    if !b.is_subset(&o) || !b.is_subset(&t) {
        return Some("REFUSE: a side removed or changed an entry");
    }
    if o.intersection(&t).any(|entry| !b.contains(entry)) {
        return Some("REFUSE: both sides added one entry");
    }
    (m != o.union(&t).cloned().collect()).then_some("WRONG: not both sides' entries")
}
/// Leaf-by-leaf three-way merge, written independently of either resolver.
/// Every line a side added is in the result; every line in the result came from a side;
/// a line neither side removed is still there.
type Owner = fn(&str) -> Vec<String>;

/// Every line inside a function with the line that declares it.
fn by_function(text: &str) -> Vec<String> {
    let mut function = "";
    let mut out = Vec::new();
    for text in text.lines() {
        if text.starts_with(' ') {
            out.push(format!("{function} | {text}"));
            continue;
        }
        if !matches!(text, "" | "}") {
            // A changed signature keeps its name.
            function = text.split('(').next().unwrap_or(text);
        }
        out.push(text.to_string());
    }
    out
}

/// Every line of a lockfile entry with the name and version it is about.
fn by_package(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for entry in text.replace("\r\n", "\n").split("\n\n") {
        let about = |line: &&str| line.starts_with("name = ") || line.starts_with("version = ");
        let owner = entry.lines().filter(about).collect::<Vec<_>>().join(" ");
        out.extend(entry.lines().filter(|l| !l.is_empty()).map(|line| {
            match line.starts_with(' ') || line.starts_with("dependencies") {
                true => format!("{owner} | {line}"),
                false => line.to_string(),
            }
        }));
    }
    out
}

fn lines_ok(sides: [&str; 4], owned: Option<Owner>) -> Result<(), String> {
    let structure = |line: &str| {
        line.trim().is_empty()
            || line.ends_with(']') && !line.contains("[[")
            || line.ends_with("dependencies = [")
    };
    let owned = sides.map(|side| match owned {
        // One line in two functions, or in two packages, is two different lines.
        Some(owner) => owner(side),
        None => side.lines().map(String::from).collect(),
    });
    let lines = owned.each_ref().map(|side| -> Vec<&str> {
        side.iter()
            .map(String::as_str)
            .filter(|l| !structure(l))
            .collect()
    });
    let counts = lines.each_ref().map(|lines| {
        let mut counts: BTreeMap<&str, i64> = BTreeMap::new();
        for line in lines {
            *counts.entry(line).or_default() += 1;
        }
        counts
    });
    let all: BTreeSet<&str> = counts.iter().flat_map(|c| c.keys().copied()).collect();
    for line in &all {
        let [b, o, t, m] = counts.each_ref().map(|c| c.get(line).copied().unwrap_or(0));
        let want = o + t - b;
        // Both sides may have made one and the same change.
        let allowed = if o > b && t > b {
            o.max(t)..=want
        } else if o < b && t < b {
            want..=o.min(t)
        } else {
            want..=want
        };
        if !allowed.contains(&m) {
            return Err(format!(
                "line {line:?}: base {b}, ours {o}, theirs {t}, merged {m}"
            ));
        }
    }

    // Two lines keep the order they had, or the one a side gave them.
    let at = lines.each_ref().map(|lines| {
        let mut at: BTreeMap<&str, usize> = BTreeMap::new();
        for (index, line) in lines.iter().enumerate() {
            at.insert(line, index);
        }
        at
    });
    let distinct = |line: &&&str| counts.iter().all(|c| c.get(**line).is_none_or(|n| *n == 1));
    let merged: Vec<&str> = all
        .iter()
        .filter(distinct)
        .filter(|line| at[3].contains_key(**line))
        .copied()
        .collect();
    for (index, x) in merged.iter().enumerate() {
        for y in &merged[index + 1..] {
            // An import added to a sorted group takes its place in that group.
            if [x, y]
                .iter()
                .any(|line| is_import(line) && !at[0].contains_key(**line))
            {
                continue;
            }
            let [b, o, t, m] = at.each_ref().map(|at| Some(at.get(x)? < at.get(y)?));
            let want = match (o, t) {
                (Some(o), Some(t)) if o != t => b.map(|b| if o == b { t } else { o }),
                (o, t) => o.or(t),
            };
            if want.is_some() && want != m {
                return Err(format!("the order of {x:?} and {y:?} changed"));
            }
        }
    }
    Ok(())
}

/// Whether two texts end their lines and end the file the same way.
fn same_ends(a: &str, b: &str) -> bool {
    let ends = |s: &str| {
        let crlf = s.contains("\r\n");
        let odd = if crlf { ['\r', '\n'] } else { ['\r', '\r'] };
        (s.ends_with('\n'), crlf, s.replace("\r\n", "").contains(odd))
    };
    ends(a) == ends(b)
}
fn is_import(line: &str) -> bool {
    let line = line.trim();
    line.starts_with("import ")
        || line.starts_with("use ")
        || line.starts_with("from ")
        || line.ends_with('"') && !line.contains([':', '=', '<'])
}
/// An attribute or comment right above an import is about that import, so it has
/// to end up above the one that the sides put there.
fn line_above_moved(sides: [&str; 4]) -> Option<String> {
    let below = sides.map(|side| {
        let lines: Vec<&str> = side.lines().collect();
        let mut below: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for pair in lines.windows(2) {
            below.entry(pair[0]).or_default().push(pair[1]);
        }
        below
    });
    let imports = |line: &str| is_import(line) && !line.starts_with("\"\"\"");
    for (line, merged) in &below[3] {
        if line.trim().is_empty() || imports(line) || line.ends_with('(') {
            continue;
        }
        let [Some(base), Some(ours), Some(theirs)] = [0, 1, 2].map(|i| below[i].get(line)) else {
            continue;
        };
        // The same line can be above several groups.
        if [base, ours, theirs].iter().any(|b| b.len() != merged.len()) {
            continue;
        }
        for (index, m) in merged.iter().enumerate() {
            let [b, o, t] = [base[index], ours[index], theirs[index]];
            let want = match () {
                _ if o == t || t == b => Some(o),
                _ if o == b => Some(t),
                _ => None,
            };
            if [b, o, t, m].into_iter().any(imports) && want != Some(m) {
                return Some(format!(
                    "an attribute or comment is above another import, {line:?}"
                ));
            }
        }
    }
    None
}
fn subseq(a: &[&str], b: &[&str]) -> bool {
    let mut i = b.iter();
    a.iter().all(|x| i.any(|y| x == y))
}

#[derive(Default)]
struct Tally {
    /// Cases like the reviewer's examples: how many, resolved, and failed.
    shapes: BTreeMap<&'static str, [usize; 3]>,
    refused: BTreeMap<&'static str, String>,
    functions: usize,
    n: usize,
    old: usize,
    new: usize,
    same: usize,
    intended: usize,
    narrow: BTreeMap<&'static str, usize>,
    lost: usize,
    bad: usize,
    groups: BTreeMap<String, usize>,
    ex: Vec<String>,
}

impl Tally {
    fn shape(&mut self, shape: Option<&'static str>, resolved: bool, failed: bool) {
        if let Some(shape) = shape {
            let counts = self.shapes.entry(shape).or_default();
            counts[0] += 1;
            counts[1] += resolved as usize;
            counts[2] += failed as usize;
        }
    }

    fn fail(&mut self, why: &str) {
        self.bad += 1;
        // Up to the names that differ from case to case.
        let ends = ["\"", " named ", " names ", " calls "].map(|end| why.find(end));
        let group = &why[..ends.into_iter().flatten().min().unwrap_or(why.len())];
        let group = match group {
            "ours" | "theirs" => "a side uses what the other changed",
            group if group.starts_with("both touched") => "both touched one name",
            group => group,
        };
        *self.groups.entry(group.trim().into()).or_default() += 1;
    }
}

/// What a reviewer found the first tiered resolver getting wrong.
fn lock_shape([base, ours, theirs]: [&Pkgs; 3], root: &str) -> Option<&'static str> {
    let name = |key: &str| key.split(' ').next().unwrap_or(key).to_string();
    let real = |key: &&String| *key != root && *key != "#hdr";
    let versions = |side: &Pkgs, of: &str| -> BTreeSet<String> {
        let same = side.iter().filter(|(key, _)| name(key) == of);
        same.map(|(_, package)| package.0.clone()).collect()
    };
    // A second version beside the one that was there is an addition.
    let changed = |side: &Pkgs, of: &str| !versions(side, of).is_superset(&versions(base, of));
    let needed_by_new = |side: &Pkgs, of: &str| {
        let new = side.iter().filter(|(key, _)| !base.contains_key(*key));
        new.flat_map(|(_, package)| &package.2)
            .any(|dep| name(dep) == of)
    };
    for key in base.keys().filter(real) {
        let of = &name(key);
        if changed(ours, of) && changed(theirs, of) && versions(ours, of) != versions(theirs, of) {
            return Some("both sides change one package's version");
        }
        for (one, other) in [(ours, theirs), (theirs, ours)] {
            if changed(one, of) && needed_by_new(other, of) {
                return Some(if versions(one, of).is_empty() {
                    "one drops a package that the other's new one needs"
                } else {
                    "one upgrades a package that the other's new one needs"
                });
            }
        }
    }
    None
}

/// The reviewer's own examples. Only the first may be resolved, with the
/// `__main__` block still last.
fn reviewer_examples() -> usize {
    let python = |add: &str| {
        format!("import sys\n\ndef a():\n    return 1\n{add}\n\nif __name__ == \"__main__\":\n    sys.exit(a())\n")
    };
    let function = |name: &str| python(&format!("\n\ndef {name}():\n    return 2\n"));
    let agg = |add: &str| format!("import matplotlib; matplotlib.use('Agg')\n{add}\nx = 1\n");
    let css = |add: &str| {
        format!("import './overrides.css'; // must win over anything from './App'\n{add}\nexport {{}};\n")
    };
    let cargo = |packages: &[(&str, &str, &str)], tail: &str| {
        let stanza = |(name, version, needs): &(&str, &str, &str)| {
            let needs = match *needs {
                "" => String::new(),
                needs => format!("dependencies = [\n \"{needs}\",\n]\n"),
            };
            format!("\n[[package]]\nname = \"{name}\"\nversion = \"{version}\"\n{needs}")
        };
        format!(
            "version = 4\n{}{tail}",
            packages.iter().map(stanza).collect::<String>()
        )
    };
    let npm = |packages: &[(&str, &str, &str)]| {
        let entry = |(name, version, needs): &(&str, &str, &str)| {
            let needs = match *needs {
                "" => String::new(),
                needs => format!(",\"dependencies\":{{\"{needs}\":\"^1.0.0\"}}"),
            };
            format!("\"node_modules/{name}\":{{\"version\":\"{version}\"{needs}}}")
        };
        let entries = packages.iter().map(entry).collect::<Vec<_>>().join(",");
        let text = format!("{{\"name\":\"app\",\"lockfileVersion\":3,\"packages\":{{{entries}}}}}");
        pretty(&text, "  ", false)
    };
    let notes = "\n[metadata]\n\"checksum a\" = \"1\"\n";
    let x = ("x", "1.0.0", "");
    let examples = [
        (
            "functions above a `__main__` block",
            "app.py",
            [python(""), function("b"), function("c")],
        ),
        (
            "imports under `matplotlib.use`",
            "plot.py",
            [
                agg(""),
                agg("import matplotlib.pyplot as plt\n"),
                agg("import numpy as np\n"),
            ],
        ),
        (
            "imports under `overrides.css`",
            "main.ts",
            [
                css(""),
                css("import { A } from './A';\n"),
                css("import { B } from './B';\n"),
            ],
        ),
        (
            "Cargo.lock: two upgrades of one crate",
            "Cargo.lock",
            [
                cargo(&[x], ""),
                cargo(&[("x", "1.1.0", "")], ""),
                cargo(&[("x", "1.2.0", "")], ""),
            ],
        ),
        (
            "Cargo.lock: a dropped crate that is needed",
            "Cargo.lock",
            [
                cargo(&[("a", "1.0.0", ""), x], ""),
                cargo(&[("a", "1.0.0", "")], ""),
                cargo(&[("a", "1.0.0", ""), x, ("y", "1.0.0", "x")], ""),
            ],
        ),
        (
            "Cargo.lock: a section after the packages",
            "Cargo.lock",
            [
                cargo(&[("a", "1.0.0", "")], notes),
                cargo(&[("a", "1.0.0", ""), ("b", "1.0.0", "")], notes),
                cargo(&[("a", "1.0.0", ""), ("c", "1.0.0", "")], notes),
            ],
        ),
        (
            "package-lock.json: an upgrade under a new package",
            "package-lock.json",
            [
                npm(&[x]),
                npm(&[("x", "2.0.0", "")]),
                npm(&[x, ("y", "1.0.0", "x")]),
            ],
        ),
    ];
    println!("the reviewer's examples");
    let mut wrong = 0;
    for (at, (name, path, [b, o, t])) in examples.iter().enumerate() {
        let functions = match at {
            0 => vec![("a".to_string(), 2, 3)],
            _ => vec![],
        };
        let (_, new) = resolve(path, &functions, [b, o, t]);
        let verdict = match new {
            None => "refused",
            Some((text, _)) if at == 0 && text.ends_with("\n    sys.exit(a())\n") => {
                "resolved, the block still last"
            }
            Some(_) => {
                wrong += 1;
                "RESOLVED WRONGLY"
            }
        };
        println!("  {name}: {verdict}");
    }
    // Each of these compiles and runs, with a name that means something else.
    let read = |import: &str, a: &str, b: &str| {
        format!("import os\n{import}\ndef read_a(p):\n    return {a}\n\ndef read_b(p):\n    return {b}\n")
    };
    let exports = |line: &str| format!("from .core import run\n{line}\n__all__ = []\n");
    let nested = |inner: &str, free: &str| {
        format!("def outer(p):\n    def inner(q):\n        return {inner}\n    return inner(p)\n\ndef free(p):\n    return {free}\n")
    };
    let reads = [("read_a".to_string(), 2, 3), ("read_b".to_string(), 5, 6)];
    let nests = [
        ("outer".to_string(), 0, 3),
        ("inner".to_string(), 1, 2),
        ("free".to_string(), 5, 6),
    ];
    for (name, path, functions, [b, o, t]) in [
        (
            "two imports of `dumps`, each used by its side",
            "app.py",
            &reads[..],
            [
                read("", "1", "2"),
                read("from marshal import dumps\n", "dumps(p)", "2"),
                read("from json import dumps\n", "1", "dumps(p)"),
            ],
        ),
        (
            "an import of `open` against a new call of the builtin",
            "app.py",
            &reads,
            [
                read("", "1", "2"),
                read("from gzip import open\n", "open(p)", "2"),
                read("", "1", "open(p)"),
            ],
        ),
        (
            "two re-exports of `dumps`",
            "pkg/__init__.py",
            &[],
            [
                exports(""),
                exports("from .fast import dumps\n"),
                exports("from .slow import dumps\n"),
            ],
        ),
        (
            "a changed nested function against a new call of the outer one",
            "app.py",
            &nests,
            [nested("1", "2"), nested("10", "2"), nested("1", "outer(p)")],
        ),
    ] {
        let refused = resolve(path, functions, [&b, &o, &t]).1.is_none();
        wrong += !refused as usize;
        let verdict = if refused {
            "refused"
        } else {
            "RESOLVED WRONGLY"
        };
        println!("  {name}: {verdict}");
    }
    println!();
    wrong
}

/// Where the generated body's function sits in `base`.
fn main_function(lang: &Lang, base: &str) -> Vec<Function> {
    let lines: Vec<&str> = base.lines().collect();
    let Some(first) = lines.iter().rposition(|line| *line == lang.body[0]) else {
        return vec![];
    };
    let length = lang.body.iter().take_while(|line| !line.is_empty()).count();
    // A bare CR in the odd file can join two of its lines.
    if lines.get(first..first + length) != lang.body.get(..length) {
        return vec![];
    }
    vec![("main".into(), first, first + length - 1)]
}

fn main() {
    let n: usize = std::env::args()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(20000);
    let seed: u64 = std::env::args()
        .nth(2)
        .and_then(|s| s.parse().ok())
        .unwrap_or(1);
    let kinds: Vec<(&str, &str, Option<&Lang>)> = vec![
        ("ts", "src/a.ts", Some(&TS)),
        ("mts", "src/a.mts", Some(&TS)),
        ("rs", "src/a.rs", Some(&RS)),
        ("py", "a.py", Some(&PY)),
        ("pyi", "a.pyi", Some(&PY)),
        ("go", "a.go", Some(&GO)),
        ("c", "a.c", Some(&C)),
        ("cpp", "a.cpp", Some(&C)),
        ("css", "a.css", Some(&CSS)),
        ("Cargo.lock", "Cargo.lock", None),
        ("package-lock.json", "package-lock.json", None),
        ("npm-shrinkwrap.json", "npm-shrinkwrap.json", None),
        ("yarn.lock*", "yarn.lock", None),
        ("package.json*", "package.json", None),
        ("package.json (real)*", "package.json", None),
        ("settings.json*", "settings.json", None),
        ("toml*", "Cargo.toml", None),
        ("toml (real)*", "Cargo.toml", None),
        ("functions .py*", "a.py", None),
        ("functions .ts*", "a.ts", None),
        ("names .py*", "a.py", None),
        ("names .ts*", "a.ts", None),
        ("names .rs*", "a.rs", None),
        ("names .go*", "a.go", None),
    ];
    let mut broken = reviewer_examples();
    println!(
        "{:<23}{:>7}{:>7}{:>7}{:>10}{:>7}{:>11}{:>9}{:>9}{:>7}",
        "kind",
        "cases",
        "old",
        "new",
        "functions",
        "equal",
        "reformatted",
        "old-only",
        "new-only",
        "failed"
    );
    for (name, path, lang) in kinds {
        let mut r = Rng(0x9E3779B97F4A7C15
            ^ seed.wrapping_mul(0xD1B54A32D192ED03)
            ^ name.len() as u64 * 7919);
        for _ in 0..8 {
            r.next();
        }
        let exception = name.ends_with('*');
        let mut tl = Tally::default();
        for _ in 0..n {
            if name.starts_with("functions") {
                let c = gen_funs(&mut r, path.ends_with("py"));
                let [b, o, t] = &c.sides;
                if o == b || t == b || o == t {
                    continue;
                }
                tl.n += 1;
                let added = |s: &str| s.matches("def ").count() > b.matches("def ").count();
                let shape = (c.tail.iter().any(|l| l.contains("__main__")) && added(o) && added(t))
                    .then_some("both add functions above a `__main__` block");
                let bad_before = tl.bad;
                let (old, new) = resolve(path, &c.symbols, [b, o, t]);
                let resolved = new.is_some();
                tl.old += old.is_some() as usize;
                if let Some((m, tier)) = new {
                    tl.new += 1;
                    tl.functions += (tier == ResolutionTier::Tier2DevMapSymbolDisjoint) as usize;
                    let mut why = lines_ok([b, o, t, &m], Some(by_function))
                        .err()
                        .or((!same_ends(b, &m)).then(|| "line endings changed".into()))
                        .or(c.linked.clone());
                    let blanks = |s: &str| s.lines().filter(|l| l.is_empty()).count();
                    if blanks(&m) + blanks(b) != blanks(o) + blanks(t) {
                        why = why.or(Some("blank lines changed".into()));
                    }
                    if !m.ends_with(&(c.tail.join("\n") + "\n")) && !c.tail.is_empty() {
                        why = Some("code after the functions moved".into());
                    }
                    let ml: Vec<&str> = m.lines().collect();
                    for (n, s) in [("ours", o), ("theirs", t)] {
                        let have: Vec<&str> = s
                            .lines()
                            .filter(|l| {
                                l.starts_with("def")
                                    || l.starts_with("export")
                                    || l.starts_with("import") && b.lines().any(|x| x == *l)
                            })
                            .filter(|l| ml.contains(l))
                            .collect();
                        if !subseq(&have, &ml) {
                            why = Some(format!("{n} reordered"));
                        }
                    }
                    if let Some(w) = why {
                        tl.fail(&w);
                        if tl.ex.len() < 3 {
                            tl.ex.push(format!("== {name}: {w}\n-- base\n{b}-- ours\n{o}-- theirs\n{t}-- merged\n{m}"));
                        }
                    }
                }
                tl.shape(shape, resolved, tl.bad > bad_before);
                continue;
            }
            if name.starts_with("names") {
                let langs = [&PY_NAMES, &TS_NAMES, &RS_NAMES, &GO_NAMES];
                let l = langs.into_iter().find(|l| l.path == path).unwrap();
                let ([b, o, t], symbols) = gen_names(&mut r, l);
                if o == b || t == b || o == t {
                    continue;
                }
                tl.n += 1;
                let group: Vec<&str> = b.lines().filter(|line| is_import(line)).collect();
                let shape = (b.contains(" group\n")
                    && group.is_sorted()
                    && group.iter().any(|line| line.contains('*')))
                .then_some("a line above a sorted group with an unnamed import");
                let bad_before = tl.bad;
                let (_, new) = resolve(path, &symbols, [&b, &o, &t]);
                let Some((m, tier)) = new else {
                    tl.shape(shape, false, false);
                    continue;
                };
                tl.new += 1;
                tl.functions += (tier == ResolutionTier::Tier2DevMapSymbolDisjoint) as usize;
                let sides = [b.as_str(), &o, &t, &m];
                let why = lines_ok(sides, Some(by_function)).err();
                let why = why.or_else(|| meaning_changed(l, sides));
                if let Some(w) = why.or_else(|| line_above_moved(sides)) {
                    tl.fail(&w);
                    if tl.ex.len() < 3 {
                        tl.ex.push(format!(
                            "== {name}: {w}\n-- base\n{b}-- ours\n{o}-- theirs\n{t}-- merged\n{m}"
                        ));
                    }
                }
                tl.shape(shape, true, tl.bad > bad_before);
                continue;
            }
            let mut docs: Option<[Doc; 3]> = None;
            let mut shape = None;
            let [b, o, t] = match lang {
                Some(l) => gen_imports(&mut r, l),
                None if name.contains("(real)") || name.starts_with("settings") => {
                    let d = gen_doc(&mut r, name.starts_with("toml"));
                    let x = [0, 1, 2].map(|i| doc_text(&d[i], name.starts_with("toml")));
                    docs = Some(d);
                    x
                }
                None => {
                    let cargo = name == "Cargo.lock";
                    let (p, root) = lock_base(&mut r, cargo);
                    let (po, pt) = (
                        lock_ops(&mut r, &p, &root, cargo),
                        lock_ops(&mut r, &p, &root, cargo),
                    );
                    shape = lock_shape([&p, &po, &pt], &root);
                    let legacy = r.p(50);
                    let ind = *["  ", "  ", "    ", "\t"].get(r.n(4)).unwrap();
                    let q = r.n(2) as u8;
                    let odd = if r.p(4) { 1 + r.n(2) as u8 } else { 0 };
                    let notes = r.p(40);
                    let mk = |r: &mut Rng, p: &Pkgs| match name {
                        "Cargo.lock" => cargo_text(p, odd, q),
                        "yarn.lock*" => yarn_text(p),
                        "toml*" => toml_text(p, r, notes),
                        _ => npm_text(p, legacy, ind, false),
                    };
                    let v = [mk(&mut r, &p), mk(&mut r, &po), mk(&mut r, &pt)];
                    let crlf = r.p(20);
                    let oddside = if r.p(3) { r.n(3) } else { 9 };
                    let mut i = 0;
                    v.map(|s| {
                        let c = crlf != (i == oddside);
                        i += 1;
                        if c {
                            s.replace('\n', "\r\n")
                        } else {
                            s
                        }
                    })
                }
            };
            if o == b || t == b || o == t {
                continue;
            } // git merges these itself
            for (line, name) in [
                (
                    "import matplotlib; matplotlib.use('Agg')",
                    "an import line that also calls `matplotlib.use`",
                ),
                (
                    "import './overrides.css'; //",
                    "a style import whose comment says ` from `",
                ),
            ] {
                if lang.is_some() && [&b, &o, &t].iter().any(|side| side.contains(line)) {
                    shape = Some(name);
                }
            }
            let bad_before = tl.bad + tl.lost;
            tl.n += 1;
            let functions: Vec<Function> = lang.map(|l| main_function(l, &b)).unwrap_or_default();
            let (old, new) = resolve(path, &functions, [&b, &o, &t]);
            let in_functions = matches!(new, Some((_, ResolutionTier::Tier2DevMapSymbolDisjoint)));
            tl.functions += in_functions as usize;
            let new = new.map(|(text, _)| text);
            tl.old += old.is_some() as usize;
            tl.new += new.is_some() as usize;
            let show = |why: &str, m: &str| {
                format!("== {name}: {why}\n-- base\n{b}-- ours\n{o}-- theirs\n{t}-- merged\n{m}-- old\n{}\n", old.clone().unwrap_or("REFUSED".into()))
            };
            let json = path.ends_with(".json");
            if let Some(m) = &new {
                let toml = path.ends_with(".toml");
                let sides = [b.as_str(), &o, &t, m];
                let mut why = if json || toml {
                    let strict = !path.contains("lock.") && !path.contains("shrinkwrap");
                    keyed_ok(sides, toml, strict).map(String::from)
                } else {
                    let yarn = (path == "yarn.lock").then(|| yarn_ok(sides)).flatten();
                    yarn.map(String::from).or(lines_ok(
                        sides,
                        (path == "Cargo.lock").then_some(by_package as Owner),
                    )
                    .err())
                };
                if lang.is_some() && why.is_none() {
                    why = line_above_moved(sides);
                }
                if why.is_none() && !same_ends(&b, m) {
                    why = Some("line endings changed".into());
                }
                if let (Some(d), None) = (&docs, &why) {
                    why = doc_dependent(d);
                    if why.is_none() && json {
                        why = doc_order_guess(d, m, path == "package.json");
                    }
                }
                if lang.is_some() && !in_functions && why.is_none() {
                    let sp = |s| str::split(s, '\n').collect::<Vec<_>>();
                    let (bl, ml) = (sp(&b), sp(m));
                    if !subseq(&bl, &ml) {
                        why = Some("base lines moved".into());
                    }
                    // group shape: replacing new lines by nothing gives base, so blank lines and separators are intact
                    let blanks = |v: &[&str]| v.iter().filter(|l| l.trim().is_empty()).count();
                    if blanks(&bl) != blanks(&ml) {
                        why = Some("blank lines changed".into());
                    }
                    if ml.len() > sp(&o).len() + sp(&t).len() - bl.len() {
                        why = Some("duplicated".into());
                    }
                }
                if let Some(w) = why {
                    tl.fail(&w);
                    if tl.ex.len() < 3 {
                        tl.ex.push(show(&w, m));
                    }
                }
            }
            match (&old, &new) {
                (Some(a), Some(c)) => {
                    if a == c {
                        tl.same += 1
                    } else {
                        // allowed difference: same lines, other order/format
                        let ok = if json {
                            let v = |s: &str| serde_json::from_str::<serde_json::Value>(s).unwrap();
                            v(a) == v(c)
                        } else {
                            let v = |s: &str| {
                                let mut x: Vec<String> = s.lines().map(String::from).collect();
                                x.sort();
                                x.dedup();
                                x
                            };
                            v(a) == v(c)
                        };
                        if ok {
                            tl.intended += 1
                        } else {
                            tl.fail("differs from old in content");
                            if tl.ex.len() < 3 {
                                tl.ex.push(show("differs from old in content", c));
                            }
                        }
                    }
                }
                (Some(a), None) => {
                    let k = narrow_reason(path, lang, [&b, &o, &t], a);
                    tl.refused.entry(k).or_insert_with(|| show(k, ""));
                    *tl.narrow.entry(k).or_default() += 1;
                    if k == "UNEXPLAINED" && tl.ex.len() < 3 {
                        tl.ex.push(show("unexplained narrowing", ""));
                    }
                }
                (None, Some(m)) if !exception && !in_functions => {
                    tl.lost += 1;
                    if tl.ex.len() < 3 {
                        tl.ex.push(show("NEW-ONLY", m));
                    }
                }
                _ => {}
            }
            tl.shape(shape, new.is_some(), tl.bad + tl.lost > bad_before);
        }
        println!(
            "{:<23}{:>7}{:>7}{:>7}{:>10}{:>7}{:>11}{:>9}{:>9}{:>7}",
            name,
            tl.n,
            tl.old,
            tl.new,
            tl.functions,
            tl.same,
            tl.intended,
            tl.narrow.values().sum::<usize>(),
            tl.lost,
            tl.bad
        );
        for (k, v) in &tl.narrow {
            println!("      old-only, {k}: {v}");
        }
        for (k, v) in &tl.groups {
            println!("      failed, {k}: {v}");
        }
        for (k, [n, resolved, failed]) in &tl.shapes {
            println!(
                "      reviewer's, {k}: {n}, resolved {resolved}, failed or new-only {failed}"
            );
        }
        for e in &tl.ex {
            eprintln!("{e}");
        }
        for e in tl.refused.values() {
            eprintln!("only the old one resolved this\n{e}");
        }
        broken += tl.lost + tl.bad + tl.narrow.get("UNEXPLAINED").copied().unwrap_or(0);
    }
    if broken > 0 {
        eprintln!("{broken} cases need an explanation");
        std::process::exit(1);
    }
}
fn narrow_reason(
    path: &str,
    lang: Option<&Lang>,
    [b, o, t]: [&str; 3],
    _old: &str,
) -> &'static str {
    if path.ends_with(".mts") || path.ends_with(".pyi") {
        return "extension no longer handled";
    }
    if o.ends_with('\n') != b.ends_with('\n') || t.ends_with('\n') != b.ends_with('\n') {
        return "final newline changed";
    }
    let ls = |s: &str| s.lines().map(|l| l.to_string()).collect::<Vec<_>>();
    if lang.is_some() {
        let (b, o, t) = (ls(b), ls(o), ls(t));
        if [&o, &t]
            .iter()
            .any(|s| s.iter().any(|l| l.contains("__future__")))
            || b.iter().any(|l| l.contains("__future__"))
        {
            return "from __future__ nearby";
        }
        let dup = |v: &[String]| {
            let i: Vec<&String> = v
                .iter()
                .filter(|l| {
                    l.contains("import ") || l.starts_with("use ") || l.trim_end().ends_with('"')
                })
                .collect();
            i.iter().collect::<BTreeSet<_>>().len() != i.len()
        };
        if dup(&b) || dup(&o) || dup(&t) {
            return "import written twice";
        }
        let refs = |v: &[String], w: &[String]| {
            let w: Vec<&str> = w.iter().map(|s| s.as_str()).collect();
            let v: Vec<&str> = v.iter().map(|s| s.as_str()).collect();
            subseq(&v, &w)
        };
        if !refs(&b, &o) || !refs(&b, &t) {
            return "a side reordered existing imports";
        }
        let new = |s: &[String]| {
            s.iter()
                .filter(|l| !b.contains(l))
                .cloned()
                .collect::<Vec<_>>()
        };
        let (no, nt) = (new(&o), new(&t));
        let unnamed = |l: &String| l.contains("import *") || l.contains("::*");
        if no.iter().filter(|l| !nt.contains(l)).any(unnamed)
            || nt.iter().filter(|l| !no.contains(l)).any(unnamed)
        {
            return "a new import that does not say its names";
        }
        let after = |s: &[String], l: &String| {
            let i = s.iter().position(|x| x == l).unwrap();
            s[..i]
                .iter()
                .rev()
                .find(|x| b.contains(x) || (no.contains(x) && nt.contains(x)))
                .cloned()
        };
        if no.iter().any(|l| nt.contains(l))
            || no
                .iter()
                .any(|l| nt.contains(l) && after(&o, l) != after(&t, l))
        {
            return "both sides added the same import to an unsorted group, at different places";
        }
        let k = (0..b.len().min(o.len()).min(t.len()))
            .take_while(|&i| b[i] == o[i] && b[i] == t[i])
            .count();
        let imp = |l: &String| {
            let l = l.trim();
            lang.unwrap().plain.contains(
                &l.strip_prefix(if lang.unwrap().go { "import " } else { "~" })
                    .unwrap_or(l),
            )
        };
        let mut g = k;
        while g > 0 && imp(&b[g - 1]) {
            g -= 1;
        }
        return if g > 0 && !b[g - 1].trim().is_empty() && b[g - 1].trim() != "import (" {
            "line directly above the group, which may belong to its first import"
        } else if (0..b.len()).any(|i| b[i].starts_with(' '))
            || o.iter()
                .chain(&t)
                .any(|l| lang.unwrap().ext != "go" && l.starts_with("  ") && imp(l))
        {
            "an import indented differently from the one above it"
        } else {
            "UNEXPLAINED"
        };
    }
    if path.ends_with(".json") {
        let ver = |s: &str| {
            s.lines()
                .filter(|l| l.contains("lockfileVersion"))
                .collect::<String>()
        };
        return if ver(o) != ver(b) || ver(t) != ver(b) {
            "lockfile format changed"
        } else {
            "a side edited or removed an entry, or both did it the same way"
        };
    }
    if path.ends_with("Cargo.lock") {
        let pk = |s: &str| {
            s.split("[[package]]")
                .skip(1)
                .map(|x| {
                    let f = |k: &str| {
                        x.lines()
                            .find_map(|l| l.strip_prefix(k).map(|v| v.to_string()))
                            .unwrap_or_default()
                    };
                    (f("name = "), f("version = "), f("source = "))
                })
                .collect::<BTreeSet<_>>()
        };
        let all: BTreeSet<_> = pk(b).into_iter().chain(pk(o)).chain(pk(t)).collect();
        let mut nv = BTreeMap::new();
        let mut nm = BTreeMap::new();
        for (n, v, _) in &all {
            *nv.entry((n, v)).or_insert(0) += 1;
            *nm.entry(n).or_insert(0) += 1;
        }
        if nv.values().any(|c| *c > 1) {
            return "one version from two sources";
        }
        if nm.values().any(|c| *c > 1) {
            return "two versions of a crate, one named without a version";
        }
        let unsorted = |s: &str| {
            s.split("dependencies = [\n").skip(1).any(|x| {
                let v: Vec<&str> = x.lines().take_while(|l| *l != "]").collect();
                !v.is_sorted_by(|a, b| a < b)
            })
        };
        if unsorted(&b.replace("\r\n", "\n"))
            || unsorted(&o.replace("\r\n", "\n"))
            || unsorted(&t.replace("\r\n", "\n"))
        {
            return "dependency list not as Cargo writes it";
        }
        let entries = |s: &str| -> BTreeSet<String> {
            let s = s.replace("\r\n", "\n");
            s.trim_end().split("\n\n").map(String::from).collect()
        };
        let (b, o, t) = (entries(b), entries(o), entries(t));
        if b.iter()
            .any(|entry| !o.contains(entry) && !t.contains(entry))
        {
            return "both sides changed one entry the same way";
        }
        return "UNEXPLAINED";
    }
    "UNEXPLAINED"
}
