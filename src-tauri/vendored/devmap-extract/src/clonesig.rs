//! Structural body signatures, computed from the parse tree.
//!
//! A clone detector needs a body identity that survives reformatting and
//! comments. Doing that on raw text means writing a per-language comment and
//! string lexer, and getting it wrong invents clones: naive `//` stripping
//! collapses `a = "//foo"` and `a = "//bar"` to the same prefix and reports two
//! unrelated functions as identical. False clones are worse than missed ones —
//! they send a reader to code that does not match.
//!
//! The parse tree already carries the answer. Comments are nodes with a
//! grammar-declared kind, whitespace is not in the tree at all, and every
//! grammar labels its own constructs. Hashing the node sequence is therefore
//! comment-immune and format-immune *by construction* rather than by a lexer we
//! maintain per language.
//!
//! Two hashes fall out of one walk:
//!
//! - `exact` additionally mixes in leaf *text*, so it changes when an
//!   identifier or literal changes. This is a Type-1 clone: the same code.
//! - `structural` mixes only node kinds, so it is blind to renaming. This is a
//!   Type-2 clone: the same shape with different names.
//!
//! Both are reported separately and never merged. "Identical code" and "the
//! same shape" are different claims, and a caller acting on the second needs to
//! know it is the second.

// Every item below this point exists only to serve `parse_impl`, so each
// carries the same gate that module does. Without it, building this crate
// with `parse` off — the configuration an embedder uses to answer questions
// about a persisted map without linking 32 C grammars — produced five
// dead-code warnings, which is what a `-D warnings` build fails on.
#[cfg(feature = "parse")]
use crate::model::{BodySignature, ExtractedCloneBlock, SHINGLE_SKETCH_LEN};

/// Below this, a body carries no evidence of duplication.
///
/// Short bodies collide constantly for uninteresting reasons: every Go
/// `func (x T) Name() string { return x.name }` is structurally identical to
/// every other, and reporting them buries the real findings.
///
/// The value is measured, not chosen for roundness. Node counts for canonical
/// trivial bodies: Python getter 15, TypeScript getter 20, Go getter 23, Rust
/// getter 24, Python one-line delegate 25. For genuine multi-statement bodies:
/// Python guard-and-call 36, Python two-statement 38, Go error wrap 43, Rust
/// three-line 52, Go three-line 60. The two populations separate between 25 and
/// 36, and 32 sits in that gap; 24 would admit the Go and Rust accessors.
///
/// A symbol under the floor gets no signature at all rather than a signature
/// that is filtered later, so `None` keeps meaning "not computed" everywhere.
#[cfg(feature = "parse")]
pub const MIN_SIGNATURE_NODES: u32 = 32;

/// Maximum number of compound sub-function AST blocks emitted per function or
/// method symbol. Bounds SQLite store growth on deeply nested ASTs.
#[cfg(feature = "parse")]
pub const MAX_CLONE_BLOCKS_PER_SYMBOL: usize = 32;

#[cfg(feature = "parse")]
const SHINGLE_WINDOW: usize = 5;

#[cfg(feature = "parse")]
const FNV_OFFSET_BASIS: u64 = 0xcbf29ce484222325;
#[cfg(feature = "parse")]
const FNV_PRIME: u64 = 0x100000001b3;

#[cfg(feature = "parse")]
const TAG_ENTER: u8 = 0x01;
#[cfg(feature = "parse")]
const TAG_LEAF_TEXT: u8 = 0x02;
#[cfg(feature = "parse")]
const TAG_EXIT: u8 = 0x03;

/// Distinct token mixed into the shingle stream on subtree exit so nesting
/// shapes are preserved in AST shingles as well as exact/structural hashes.
#[cfg(feature = "parse")]
const SHINGLE_EXIT_TOKEN: u64 = 0x9e37_79b9_7f4a_7c15;

#[cfg(feature = "parse")]
#[inline]
fn mix(hash: u64, bytes: &[u8]) -> u64 {
    bytes.iter().fold(hash, |acc, byte| {
        (acc ^ u64::from(*byte)).wrapping_mul(FNV_PRIME)
    })
}

/// Mix a tagged, length-prefixed slice so token boundaries can never collide
/// (`"ab"+"c"` != `"a"+"bc"`).
#[cfg(feature = "parse")]
#[inline]
fn mix_delimited(hash: u64, tag: u8, bytes: &[u8]) -> u64 {
    let hash = mix(hash, &[tag]);
    let len = (bytes.len() as u32).to_le_bytes();
    let hash = mix(hash, &len);
    mix(hash, bytes)
}

/// Deterministic universal hash parameters `(a, b)` for the 32 MinHash lanes.
/// Every `a` is odd so `a * x + b` is a bijection on `u64`.
#[cfg(feature = "parse")]
const MINHASH_SEEDS: [(u64, u64); SHINGLE_SKETCH_LEN] = [
    (0x9e3779b97f4a7c15, 0xbf58476d1ce4e5b9),
    (0x94d049bb133111eb, 0x369dea0f31a53f85),
    (0xd6e8feb86659fd93, 0xa0761d6478bd642f),
    (0xe7037ed1a0b428db, 0x8ebc6af09c88c6e3),
    (0x589965cc75374cc3, 0x1d8e4e27c47d124f),
    (0xeb44accab455d165, 0xf1bbcdcbfa540013),
    (0x2545f4914f6cdd1d, 0x6c62272e07bb0142),
    (0x632be59bd9b4e019, 0x9e3779b185ebca87),
    (0xc2b2ae3d27d4eb4f, 0x165667b19e3779f9),
    (0x85ebca77c2b2ae63, 0x27d4eb2f165667c5),
    (0x4cf5ad432745937f, 0x517cc1b727220a95),
    (0x9fb21c651e98df25, 0x286be17e1a5a3c6b),
    (0x7feb352d94d049bb, 0x846ca68b133111eb),
    (0x3c79ac492ba7b653, 0x1c69b3f74ac4ae35),
    (0x6a09e667f3bcc909, 0xbb67ae8584caa73b),
    (0x3c6ef372fe94f82b, 0xa54ff53a5f1d36f1),
    (0x510e527fade682d1, 0x9b05688c2b3e6c1f),
    (0x1f83d9abfb41bd6b, 0x5be0cd19137e2179),
    (0x428a2f98d728ae23, 0x7137449123ef65cd),
    (0xb5c0fbcfec4d3b2f, 0xe9b5dba58189dbbc),
    (0x3956c25bf348b539, 0x59f111f1b605d019),
    (0x923f82a4af194f9b, 0xab1c5ed5da6d8118),
    (0xd807aa98a3030243, 0x12835b0145706fbe),
    (0x243185be4ee4b28d, 0x550c7dc3d5ffb4e2),
    (0x72be5d74f27b896f, 0x80deb1fe3b1696b1),
    (0x9bdc06a725c71235, 0xc19bf174cf692694),
    (0xe49b69c19ef14ad3, 0xefbe4786384f25e3),
    (0x0fc19dc68b8cd5b5, 0x240ca1cc77ac9c65),
    (0x2de92c6f592b0275, 0x4a7484aa6ea6e483),
    (0x5cb0a9dcbd41fbd5, 0x76f988da831153b5),
    (0x983e5152ee66dfab, 0xa831c66d2db43210),
    (0xb00327c898fb213f, 0xbf597fc7beef0ee4),
];

/// Whether a node kind names a comment in some grammar.
///
/// Grammars disagree on spelling — `comment`, `line_comment`, `block_comment`,
/// `doc_comment`, `html_comment` — but every one of them contains "comment",
/// and no non-comment kind in the 31 linked grammars does. Matching on the
/// substring covers grammars this file has never been tested against, which is
/// the point: a grammar added later must not start injecting comment text into
/// body identity without anyone noticing.
#[cfg(feature = "parse")]
#[inline]
fn is_comment_kind(kind: &str) -> bool {
    kind.contains("comment")
}

#[cfg(feature = "parse")]
mod parse_impl {
    use std::cell::{Cell, RefCell};
    use std::collections::HashMap;
    use std::sync::{OnceLock, RwLock};

    use super::*;
    use crate::model::{ExtractedSymbol, Span, SymbolKind};
    use crate::syntax::{Node, NodeIdBuildHasher};
    use crate::treesitter::DEADLINE_CHECK_STRIDE;

    /// What mixing one fixed byte string does to an FNV-1a state.
    ///
    /// `(h ^ b) * P` touches only the low byte of `h` before a multiplication,
    /// so a whole string is `h * P^len` plus a term decided by that low byte.
    /// One multiply and one load replace two operations per byte.
    struct Step {
        mul: u64,
        add: [u64; 256],
    }

    impl Step {
        /// The step for mixing `len` bytes the way `run` does.
        fn of(len: usize, run: impl Fn(u64) -> u64) -> Box<Self> {
            let mul = (0..len).fold(1u64, |mul, _| mul.wrapping_mul(FNV_PRIME));
            let add = std::array::from_fn(|low| {
                run(low as u64).wrapping_sub(mul.wrapping_mul(low as u64))
            });
            Box::new(Step { mul, add })
        }

        #[inline]
        fn apply(&self, hash: u64) -> u64 {
            hash.wrapping_mul(self.mul)
                .wrapping_add(self.add[(hash & 0xff) as usize])
        }
    }

    /// Bytes [`mix_delimited`] mixes before the text: the tag and the length.
    const DELIMITER_BYTES: usize = 1 + size_of::<u32>();

    /// [`mix_delimited`] for a leaf's text, with the delimiter from a table for
    /// the lengths names and operators have.
    #[inline]
    fn mix_leaf_text(hash: u64, text: &[u8]) -> u64 {
        const TABLED: usize = 32;
        static DELIMITERS: [OnceLock<Box<Step>>; TABLED] = [const { OnceLock::new() }; TABLED];
        let Some(delimiter) = DELIMITERS.get(text.len()) else {
            return mix_delimited(hash, TAG_LEAF_TEXT, text);
        };
        let delimiter = delimiter.get_or_init(|| {
            let len = (text.len() as u32).to_le_bytes();
            Step::of(DELIMITER_BYTES, |hash| {
                mix(mix(hash, &[TAG_LEAF_TEXT]), &len)
            })
        });
        mix(delimiter.apply(hash), text)
    }

    /// What these passes need to know of one node kind.
    struct Kind {
        comment: bool,
        nested_declaration: bool,
        compound_block: bool,
        /// Its shingle token: the kind's own entry, mixed from the basis.
        token: u64,
        name: &'static str,
        /// Entering a node of this kind. Built when first seen, because a
        /// grammar has hundreds of kinds and a repository uses few.
        enter: OnceLock<Box<Step>>,
    }

    impl Kind {
        #[inline]
        fn enter(&self) -> &Step {
            self.enter.get_or_init(|| {
                let name = self.name.as_bytes();
                Step::of(DELIMITER_BYTES + name.len(), |hash| {
                    mix_delimited(hash, TAG_ENTER, name)
                })
            })
        }
    }

    /// The kinds of `node`'s grammar, by [`Node::kind_slot`]. One leaked table
    /// per linked grammar, like the grammar tables in `crate::syntax`.
    fn kinds_of(node: Node) -> &'static [Kind] {
        static KNOWN: RwLock<Vec<(usize, &'static [Kind])>> = RwLock::new(Vec::new());
        let names = node.kinds();
        let key = names.as_ptr() as usize;
        let find = |known: &[(usize, &'static [Kind])]| {
            let found = known.iter().find(|(grammar, _)| *grammar == key);
            found.map(|(_, kinds)| *kinds)
        };
        let known = KNOWN.read().unwrap_or_else(|held| held.into_inner());
        if let Some(kinds) = find(&known) {
            return kinds;
        }
        drop(known);
        let mut known = KNOWN.write().unwrap_or_else(|held| held.into_inner());
        if let Some(kinds) = find(&known) {
            return kinds;
        }
        let kinds: Vec<Kind> = names
            .iter()
            .map(|name| Kind {
                comment: is_comment_kind(name),
                nested_declaration: is_nested_declaration_kind(name),
                compound_block: is_compound_block_kind(name),
                token: mix_delimited(FNV_OFFSET_BASIS, TAG_ENTER, name.as_bytes()),
                name,
                enter: OnceLock::new(),
            })
            .collect();
        let kinds: &'static [Kind] = Box::leak(kinds.into_boxed_slice());
        known.push((key, kinds));
        kinds
    }

    /// Visit the subtree of `node` as balanced enter and exit events, comments
    /// and what is under them left out.
    ///
    /// Balanced, so distinct nesting shapes with the same pre-order kinds make
    /// distinct sequences. A cursor rather than recursion: a deeply nested
    /// expression must not overflow the stack.
    #[inline]
    fn walk_events<'tree>(
        node: Node<'tree>,
        kinds: &[Kind],
        mut enter: impl FnMut(Node<'tree>, usize, bool),
        mut exit: impl FnMut(),
    ) {
        let mut cursor = node.walk();
        loop {
            let current = cursor.node();
            let slot = current.kind_slot();
            if !kinds[slot].comment {
                let leaf = !cursor.goto_first_child();
                enter(current, slot, leaf);
                if !leaf {
                    continue;
                }
                exit();
            }
            while !cursor.goto_next_sibling() {
                if !cursor.goto_parent() {
                    return;
                }
                exit();
            }
        }
    }

    /// `(exact, structural)` over the subtree at `node`: Type-1 and Type-2.
    ///
    /// Anonymous nodes are hashed alongside named ones because in tree-sitter an
    /// anonymous node's kind *is* its text. Dropping them would erase operators
    /// and keywords, and `a + b` would carry the same structural signature as
    /// `a - b` — a "same shape" report that is simply wrong.
    fn subtree_hashes(node: Node, source: &str, kinds: &[Kind]) -> (u64, u64) {
        let bytes = source.as_bytes();
        let hashes = Cell::new((FNV_OFFSET_BASIS, FNV_OFFSET_BASIS));
        walk_events(
            node,
            kinds,
            |current, slot, leaf| {
                let step = kinds[slot].enter();
                let (exact, structural) = hashes.get();
                let mut exact = step.apply(exact);
                if leaf {
                    // A leaf carries the only text the kind sequence cannot: the
                    // identifier or literal. It separates Type-1 from Type-2.
                    if let Some(text) = bytes.get(current.byte_range()) {
                        exact = mix_leaf_text(exact, text);
                    }
                }
                hashes.set((exact, step.apply(structural)));
            },
            || {
                let (exact, structural) = hashes.get();
                hashes.set((mix(exact, &[TAG_EXIT]), mix(structural, &[TAG_EXIT])));
            },
        );
        hashes.get()
    }

    /// Computes a comment-immune, whitespace-immune Type-1 exact AST hash over
    /// an arbitrary tree-sitter node (such as a file's root node) with no
    /// minimum node floor.
    pub fn exact_hash_of_node(node: Node, source: &str) -> u64 {
        subtree_hashes(node, source, kinds_of(node)).0
    }

    /// Hash the subtree rooted at `node` into a Type-1 exact signature, a
    /// Type-2 structural signature, and a Type-3 AST shingle MinHash sketch.
    ///
    /// Returns `None` when the body is smaller than [`MIN_SIGNATURE_NODES`],
    /// which is a claim about the *body*, not a failure: there is nothing there
    /// to duplicate.
    pub fn signature_of(node: Node, source: &str) -> Option<BodySignature> {
        BodySignatures::new(node, source).of(node)
    }

    /// The signatures of the bodies in one tree.
    ///
    /// A block is hashed again for every block and body around it, and the
    /// sketch is the dear part: 32 permutations of every token window. The
    /// windows of a body are a run of its file's, and few of them are distinct,
    /// so they are permuted once here and each sketch takes minima over a run.
    pub struct BodySignatures<'tree, 'source> {
        root: Node<'tree>,
        source: &'source str,
        kinds: &'static [Kind],
        shingles: Option<Shingles>,
    }

    /// The token sequence of one tree, as windows of [`SHINGLE_WINDOW`].
    struct Shingles {
        /// By node position from the root: the tokens of its entry and exit, or
        /// [`UNTOKENED`] under a comment.
        entry: Vec<u32>,
        exit: Vec<u32>,
        /// By token: which distinct window starts there.
        windows: Vec<u32>,
        /// By distinct window: its hash under each of [`MINHASH_SEEDS`].
        permuted: Vec<[u32; SHINGLE_SKETCH_LEN]>,
        /// By distinct window: the last sketch that counted it.
        counted: Vec<u32>,
        sketches: u32,
    }

    const UNTOKENED: u32 = u32::MAX;

    /// The token of leaving a node, among tokens that are kind slots.
    const EXIT: u16 = u16::MAX;

    impl Shingles {
        /// `None` when the file's deadline passed first, which is latched.
        fn build(root: Node, kinds: &[Kind]) -> Option<Self> {
            let nodes = root.descendant_count();
            let tokens = RefCell::new(Vec::<u16>::with_capacity(2 * nodes));
            let mut entry = vec![UNTOKENED; nodes];
            let exit = RefCell::new(vec![UNTOKENED; nodes]);
            let open = RefCell::new(Vec::<u32>::new());
            walk_events(
                root,
                kinds,
                |node, slot, _| {
                    let position = node.position() - root.position();
                    let mut tokens = tokens.borrow_mut();
                    entry[position] = tokens.len() as u32;
                    open.borrow_mut().push(position as u32);
                    tokens.push(slot as u16);
                },
                || {
                    if let Some(position) = open.borrow_mut().pop() {
                        let mut tokens = tokens.borrow_mut();
                        exit.borrow_mut()[position as usize] = tokens.len() as u32;
                        tokens.push(EXIT);
                    }
                },
            );
            let (tokens, exit) = (tokens.into_inner(), exit.into_inner());
            let value = |token: u16| match kinds.get(token as usize) {
                Some(kind) => kind.token,
                None => SHINGLE_EXIT_TOKEN,
            };
            let mut known: HashMap<(u64, u64), u32, NodeIdBuildHasher> = HashMap::default();
            let mut windows = Vec::with_capacity(tokens.len());
            let mut permuted = Vec::new();
            for (at, window) in tokens.windows(SHINGLE_WINDOW).enumerate() {
                if at % DEADLINE_CHECK_STRIDE as usize == 0
                    && crate::treesitter::walk_deadline_passed()
                {
                    return None;
                }
                let (first, rest) = window.split_first().expect("a window is not empty");
                let packed = rest.iter().fold(0u64, |packed, token| {
                    packed << u16::BITS | u64::from(*token)
                });
                windows.push(
                    *known.entry((u64::from(*first), packed)).or_insert_with(|| {
                        let hash = window.iter().fold(FNV_OFFSET_BASIS, |hash, &token| {
                            mix(hash, &value(token).to_le_bytes())
                        });
                        permuted.push(
                            MINHASH_SEEDS
                                .map(|(a, b)| (hash.wrapping_mul(a).wrapping_add(b) >> 32) as u32),
                        );
                        permuted.len() as u32 - 1
                    }),
                );
            }
            Some(Shingles {
                entry,
                exit,
                windows,
                counted: vec![0; permuted.len()],
                permuted,
                sketches: 0,
            })
        }

        fn sketch(&mut self, entry: u32, exit: u32) -> Option<[u32; SHINGLE_SKETCH_LEN]> {
            let last = (exit as usize + 1).checked_sub(SHINGLE_WINDOW)?;
            let windows = self.windows.get(entry as usize..=last)?;
            self.sketches += 1;
            let mut sketch = [u32::MAX; SHINGLE_SKETCH_LEN];
            for &window in windows {
                let counted = &mut self.counted[window as usize];
                if *counted == self.sketches {
                    continue;
                }
                *counted = self.sketches;
                for (slot, permuted) in sketch.iter_mut().zip(&self.permuted[window as usize]) {
                    *slot = (*slot).min(*permuted);
                }
            }
            Some(sketch)
        }
    }

    impl<'tree, 'source> BodySignatures<'tree, 'source> {
        pub fn new(root: Node<'tree>, source: &'source str) -> Self {
            BodySignatures {
                root,
                source,
                kinds: kinds_of(root),
                shingles: None,
            }
        }

        /// The signature of `node`, which is in this tree. See [`signature_of`].
        fn of(&mut self, node: Node<'tree>) -> Option<BodySignature> {
            if self.kinds[node.kind_slot()].comment
                || node.descendant_count() < MIN_SIGNATURE_NODES as usize
            {
                return None;
            }
            if self.shingles.is_none() {
                self.shingles = Some(Shingles::build(self.root, self.kinds)?);
            }
            let shingles = self.shingles.as_mut()?;
            let position = node.position() - self.root.position();
            let (entry, exit) = (shingles.entry[position], shingles.exit[position]);
            if entry == UNTOKENED {
                // Under a comment, which the file's sequence leaves out.
                return signature_of(node, self.source);
            }
            // Entries and exits balance, so half the run is entries.
            let nodes = (exit - entry).div_ceil(2);
            if nodes < MIN_SIGNATURE_NODES {
                return None;
            }
            let (exact, structural) = subtree_hashes(node, self.source, self.kinds);
            Some(BodySignature {
                exact,
                structural,
                nodes,
                sketch: shingles.sketch(entry, exit),
            })
        }
    }

    /// Isolate the body subtree of a declaration node so that the symbol's own
    /// name, visibility modifiers, decorators, and return type do not leak into
    /// its body identity.
    ///
    /// Prefers `child_by_field_name("body")` (the convention across most
    /// tree-sitter grammars), unwraps decorator/export wrappers, and handles
    /// grammar-specific type body shapes such as Go `type_declaration` ->
    /// `type_spec` -> `type` (`struct_type` / `interface_type`).
    pub fn body_node_of<'a>(mut node: Node<'a>, kind: SymbolKind) -> Option<Node<'a>> {
        // Unwrap common declaration wrappers so decorators/exports do not hide
        // the inner declaration's `body` field.
        for _ in 0..4 {
            match node.kind() {
                "decorated_definition" => {
                    node = node.child_by_field_name("definition")?;
                }
                "export_statement" => {
                    node = node.child_by_field_name("declaration")?;
                }
                "type_declaration" => {
                    // Go `type Foo struct { ... }` wraps `type_spec`.
                    let mut cursor = node.walk();
                    let spec = node
                        .named_children(&mut cursor)
                        .find(|c| c.kind() == "type_spec")?;
                    node = spec;
                }
                _ => break,
            }
        }

        if let Some(body) = node.child_by_field_name("body") {
            return Some(body);
        }

        // Go `type_spec` exposes the struct/interface definition on field `type`.
        if node.kind() == "type_spec" {
            if let Some(ty) = node.child_by_field_name("type") {
                return Some(ty);
            }
        }

        // Grammar-specific named body fields for declarations without a `body` field.
        for field in ["block", "fields", "variants", "members", "declaration_list"] {
            if let Some(child) = node.child_by_field_name(field) {
                return Some(child);
            }
        }

        // Fallback: look for a direct named child whose grammar kind is a
        // body container.
        let is_type = matches!(
            kind,
            SymbolKind::Class
                | SymbolKind::Struct
                | SymbolKind::Trait
                | SymbolKind::Interface
                | SymbolKind::Enum
        );
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            let ck = child.kind();
            let matched = if is_type {
                matches!(
                    ck,
                    "class_body"
                        | "interface_body"
                        | "enum_body"
                        | "field_declaration_list"
                        | "ordered_field_declaration_list"
                        | "declaration_list"
                        | "enum_variant_list"
                        | "enumerator_list"
                        | "struct_type"
                        | "interface_type"
                        | "object_type"
                        | "member_declaration_list"
                        | "block"
                        | "body_statement"
                )
            } else {
                matches!(
                    ck,
                    "block"
                        | "statement_block"
                        | "compound_statement"
                        | "function_body"
                        | "body_statement"
                        | "suite"
                )
            };
            if matched {
                return Some(child);
            }
        }
        None
    }

    /// Whether a symbol kind names something with a body worth comparing.
    ///
    /// `File` and `Module` are excluded deliberately. Their spans subsume every
    /// symbol inside them, so a single duplicated helper would report the
    /// function, its class, and its whole file as three separate findings of
    /// the same fact. `Field` and `Variable` are excluded because their spans
    /// are declarations, not bodies.
    fn has_comparable_body(kind: SymbolKind) -> bool {
        matches!(
            kind,
            SymbolKind::Function
                | SymbolKind::Method
                | SymbolKind::Class
                | SymbolKind::Struct
                | SymbolKind::Trait
                | SymbolKind::Interface
                | SymbolKind::Enum
        )
    }

    /// Whether a tree-sitter node kind is an eligible compound sub-function AST
    /// block (loop, conditional, match arm, exception/resource block, or nested
    /// statement block).
    fn is_compound_block_kind(kind: &str) -> bool {
        matches!(
            kind,
            "for_statement"
                | "for_in_statement"
                | "for_of_statement"
                | "for_expression"
                | "while_statement"
                | "while_expression"
                | "loop_expression"
                | "do_statement"
                | "enhanced_for_statement"
                | "foreach_statement"
                | "repeat_statement"
                | "if_statement"
                | "if_expression"
                | "elif_clause"
                | "else_clause"
                | "switch_statement"
                | "switch_expression"
                | "expression_switch_statement"
                | "type_switch_statement"
                | "select_statement"
                | "when_expression"
                | "match_expression"
                | "match_arm"
                | "switch_case"
                | "switch_default"
                | "case_clause"
                | "expression_case"
                | "default_case"
                | "case_statement"
                | "when_entry"
                | "try_statement"
                | "try_expression"
                | "except_clause"
                | "catch_clause"
                | "finally_clause"
                | "with_statement"
                | "synchronized_statement"
                | "block"
                | "statement_block"
                | "compound_statement"
                | "unsafe_block"
                | "async_block"
        )
    }

    /// Whether a node opens a nested declaration that has its own symbol entry
    /// (so sub-function block extraction should not attribute its inner blocks
    /// to the outer function).
    fn is_nested_declaration_kind(kind: &str) -> bool {
        matches!(
            kind,
            "function_definition"
                | "function_item"
                | "function_declaration"
                | "method_definition"
                | "method_declaration"
                | "class_definition"
                | "class_declaration"
                | "struct_item"
                | "impl_item"
                | "trait_item"
        )
    }

    /// Hash a declaration with its body excluded.
    ///
    /// This is the half of a symbol its callers depend on: the name, the
    /// parameter list, the return type, the modifiers. Changing it can break a
    /// call site; changing the body cannot.
    ///
    /// Returns `None` when the grammar exposes no `body` field on this node.
    /// Most grammars name it `body` on exactly the constructs that have one, so
    /// its absence usually means the node is a declaration without a body — but
    /// it can also mean a grammar spells the field differently, and this cannot
    /// tell those apart. `None` therefore means "no declaration/body split was
    /// available here", never "the declaration did not change".
    pub fn declaration_hash_of(node: Node, source: &str) -> Option<u64> {
        let body = node.child_by_field_name("body")?;
        let body_range = body.byte_range();
        let bytes = source.as_bytes();
        let mut hash = FNV_OFFSET_BASIS;

        let kinds = kinds_of(node);
        let mut cursor = node.walk();
        loop {
            let current = cursor.node();
            let kind = &kinds[current.kind_slot()];
            let range = current.byte_range();
            // Skip the body subtree wholesale. Comparing ranges rather than
            // node identity keeps this correct for grammars that wrap the body
            // in an extra node.
            let in_body = range.start >= body_range.start && range.end <= body_range.end;
            if !kind.comment && !in_body {
                hash = mix(hash, kind.name.as_bytes());
                if cursor.goto_first_child() {
                    continue;
                }
                if let Some(text) = bytes.get(range) {
                    hash = mix(hash, text);
                }
            }
            while !cursor.goto_next_sibling() {
                if !cursor.goto_parent() {
                    return Some(hash);
                }
            }
        }
    }

    /// Stamp every eligible symbol in `symbols` with its isolated body signature.
    ///
    /// Runs as a second pass over the tree rather than inside the extraction
    /// walk: the walk emits symbols from thirty-odd language-specific arms, and
    /// threading a hash through each is thirty places to forget one. Locating
    /// the node from the span keeps this a single owner.
    pub fn stamp_signatures(symbols: &mut [ExtractedSymbol], bodies: &mut BodySignatures) {
        let (root, source) = (bodies.root, bodies.source);
        for symbol in symbols.iter_mut() {
            if crate::treesitter::walk_deadline_passed() {
                break;
            }
            if !has_comparable_body(symbol.kind) {
                continue;
            }
            let start = symbol.span.start_byte;
            let end = symbol.span.end_byte;
            if end <= start || end > source.len() {
                continue;
            }
            // `descendant_for_byte_range` returns the smallest node spanning
            // the range, which for a symbol span is the declaration node the
            // extractor took the span from. Isolate its body so the symbol's
            // own name, visibility, decorators, and return type do not leak
            // into its body identity.
            let Some(node) = root.descendant_for_byte_range(start, end) else {
                continue;
            };
            let Some(body) = body_node_of(node, symbol.kind) else {
                continue;
            };
            symbol.body_signature = bodies.of(body);
        }
    }

    /// Extract eligible compound sub-function AST blocks (`>= MIN_SIGNATURE_NODES`
    /// nodes) inside `Function` and `Method` bodies, capped at
    /// [`MAX_CLONE_BLOCKS_PER_SYMBOL`] per symbol.
    pub fn extract_clone_blocks(
        symbols: &[ExtractedSymbol],
        bodies: &mut BodySignatures,
    ) -> Vec<ExtractedCloneBlock> {
        let (root, source, kinds) = (bodies.root, bodies.source, bodies.kinds);
        let mut blocks = Vec::new();
        for symbol in symbols {
            if crate::treesitter::walk_deadline_passed() {
                break;
            }
            if !matches!(symbol.kind, SymbolKind::Function | SymbolKind::Method) {
                continue;
            }
            let start = symbol.span.start_byte;
            let end = symbol.span.end_byte;
            if end <= start || end > source.len() {
                continue;
            }
            let Some(decl) = root.descendant_for_byte_range(start, end) else {
                continue;
            };
            let Some(body) = body_node_of(decl, symbol.kind) else {
                continue;
            };
            let body_range = body.byte_range();
            let mut emitted_for_symbol = 0usize;

            let mut cursor = body.walk();
            let mut inside = cursor.goto_first_child();
            while inside {
                let current = cursor.node();
                let kind = &kinds[current.kind_slot()];
                if current.is_named() && crate::treesitter::walk_deadline_passed() {
                    break;
                }
                let skipped = !current.is_named() || kind.comment || kind.nested_declaration;
                let range = current.byte_range();
                if !skipped && kind.compound_block && range != body_range {
                    if let Some(sig) = bodies.of(current) {
                        blocks.push(ExtractedCloneBlock {
                            owner_name: symbol.name.clone(),
                            owner_qualified_name: symbol.qualified_name.clone(),
                            block_kind: kind.name.to_string(),
                            span: Span {
                                start_byte: range.start,
                                end_byte: range.end,
                            },
                            exact: sig.exact,
                            structural: sig.structural,
                            nodes: sig.nodes,
                            sketch: sig.sketch,
                        });
                        emitted_for_symbol += 1;
                        if emitted_for_symbol >= MAX_CLONE_BLOCKS_PER_SYMBOL {
                            break;
                        }
                    }
                }
                if !skipped && cursor.goto_first_child() {
                    continue;
                }
                while inside && !cursor.goto_next_sibling() {
                    inside = cursor.goto_parent();
                }
            }
        }
        blocks
    }

    /// Stamp every symbol with its declaration hash.
    ///
    /// Separate from [`stamp_signatures`] and deliberately not filtered by
    /// [`has_comparable_body`] or the size floor: a `Field`, an accessor, and a
    /// one-line delegate all have declarations that callers bind to.
    pub fn stamp_declaration_hashes(symbols: &mut [ExtractedSymbol], root: Node, source: &str) {
        for symbol in symbols.iter_mut() {
            if crate::treesitter::walk_deadline_passed() {
                break;
            }
            let start = symbol.span.start_byte;
            let end = symbol.span.end_byte;
            if end <= start || end > source.len() {
                continue;
            }
            let Some(node) = root.descendant_for_byte_range(start, end) else {
                continue;
            };
            symbol.declaration_hash = declaration_hash_of(node, source);
        }
    }
}

#[cfg(feature = "parse")]
pub use parse_impl::{
    body_node_of, declaration_hash_of, exact_hash_of_node, extract_clone_blocks, signature_of,
    stamp_declaration_hashes, stamp_signatures, BodySignatures,
};

#[cfg(all(test, feature = "parse"))]
mod tests {
    use super::*;
    use crate::extract_file;
    use crate::model::ExtractedSymbol;

    fn sig(path: &str, source: &str, name: &str) -> Option<BodySignature> {
        let extraction = extract_file(path, source);
        extraction
            .symbols
            .iter()
            .find(|s: &&ExtractedSymbol| s.name == name)
            .and_then(|s| s.body_signature)
    }

    const BODY: &str = r#"
    total = 0
    for row in rows:
        if row.active:
            total += row.amount * rate
        else:
            total -= row.penalty
    return total
"#;

    #[test]
    fn reformatting_and_comments_do_not_change_body_identity() {
        let plain = format!("def compute(rows, rate):{BODY}");
        let commented = format!(
            "def compute(rows, rate):\n    # running total\n{}",
            BODY.trim_start_matches('\n')
        );
        let a = sig("a.py", &plain, "compute").expect("plain body signed");
        let b = sig("b.py", &commented, "compute").expect("commented body signed");
        assert_eq!(
            a.exact, b.exact,
            "a comment changed body identity; comments are not code"
        );
    }

    #[test]
    fn renaming_changes_exact_but_not_structural() {
        let original = format!("def compute(rows, rate):{BODY}");
        let renamed = format!("def compute(rows, rate):{}", BODY.replace("total", "sum_"));
        let a = sig("a.py", &original, "compute").expect("original signed");
        let b = sig("b.py", &renamed, "compute").expect("renamed signed");
        assert_ne!(
            a.exact, b.exact,
            "renaming a variable must change the Type-1 signature"
        );
        assert_eq!(
            a.structural, b.structural,
            "renaming a variable must not change the Type-2 signature"
        );
    }

    /// The defect that ruled out text-based normalisation.
    ///
    /// A hand-written comment stripper that scans for `//` outside no string
    /// context truncates both of these to `url = "`, making two functions that
    /// fetch different hosts indistinguishable. The tree never sees a comment
    /// here at all, because there is none.
    #[test]
    fn comment_markers_inside_string_literals_are_not_comments() {
        let a = r#"
function fetchPrimary(client, options) {
  const url = "//primary.example/api/v1/records";
  const parsed = new URL(url, window.location.href);
  return client.get(parsed, options).then((r) => r.json());
}
"#;
        let b = r#"
function fetchPrimary(client, options) {
  const url = "//replica.example/api/v1/records";
  const parsed = new URL(url, window.location.href);
  return client.get(parsed, options).then((r) => r.json());
}
"#;
        let sa = sig("a.js", a, "fetchPrimary").expect("a signed");
        let sb = sig("b.js", b, "fetchPrimary").expect("b signed");
        assert_ne!(
            sa.exact, sb.exact,
            "two different URLs collapsed to one signature: a comment stripper \
             ate the string body and invented a clone"
        );
        assert_eq!(
            sa.structural, sb.structural,
            "same code shape, different literal: that is a Type-2 match"
        );
    }

    #[test]
    fn identical_bodies_in_different_files_share_a_signature() {
        let body = format!("def compute(rows, rate):{BODY}");
        let a = sig("pkg/a.py", &body, "compute").expect("a signed");
        let b = sig("other/b.py", &body, "compute").expect("b signed");
        assert_eq!(a.exact, b.exact);
        assert_eq!(a.structural, b.structural);
        assert_eq!(a.nodes, b.nodes);
    }

    #[test]
    fn a_symbol_name_is_not_part_of_its_body_identity() {
        // Two functions with the same body under different names are Type-1
        // exact clones as well as structural clones. Isolating the body keeps
        // the declaration's own identifier out of both hashes.
        let a = format!("def compute(rows, rate):{BODY}");
        let b = format!("def calculate(rows, rate):{BODY}");
        let sa = sig("a.py", &a, "compute").expect("a signed");
        let sb = sig("b.py", &b, "calculate").expect("b signed");
        assert_eq!(
            sa.exact, sb.exact,
            "renaming the function changed its exact body identity"
        );
        assert_eq!(
            sa.structural, sb.structural,
            "renaming the function changed its body shape"
        );
    }

    #[test]
    fn visibility_decorators_and_return_types_do_not_change_body_identity() {
        let py_plain = format!("def compute(rows, rate):{BODY}");
        let py_decorated = format!("@cache\n@log_calls\ndef calculate(rows, rate) -> float:{BODY}");
        let pa = sig("a.py", &py_plain, "compute").expect("plain python signed");
        let pb = sig("b.py", &py_decorated, "calculate").expect("decorated python signed");
        assert_eq!(pa.exact, pb.exact);
        assert_eq!(pa.structural, pb.structural);

        let rs_priv = r#"
fn compute(rows: &[Row], rate: f64) -> f64 {
    let mut total = 0.0;
    for row in rows {
        if row.active {
            total += row.amount * rate;
        } else {
            total -= row.penalty;
        }
    }
    total
}
"#;
        let rs_pub = r#"
pub async fn calculate(rows: &[Row], rate: f64) -> Result<f64, Error> {
    let mut total = 0.0;
    for row in rows {
        if row.active {
            total += row.amount * rate;
        } else {
            total -= row.penalty;
        }
    }
    total
}
"#;
        let ra = sig("a.rs", rs_priv, "compute").expect("priv rust signed");
        let rb = sig("b.rs", rs_pub, "calculate").expect("pub rust signed");
        assert_eq!(ra.exact, rb.exact);
        assert_eq!(ra.structural, rb.structural);
    }

    #[test]
    fn renamed_duplicate_types_share_exact_body_signature() {
        let fields = "\tPath string\n\tLine int\n\tText string\n\tScore float64\n\tKind string\n\tOwner string\n\tDepth int\n\tRatio float64\n\tLabel string\n\tCount int\n\tFlags int\n\tNote string\n";
        let go_a = format!("package p\n\ntype Match struct {{\n{fields}}}\n");
        let go_b = format!("package p\n\ntype Skipped struct {{\n{fields}}}\n");
        let sa = sig("a.go", &go_a, "Match").expect("go Match signed");
        let sb = sig("b.go", &go_b, "Skipped").expect("go Skipped signed");
        assert_eq!(sa.exact, sb.exact, "renamed Go structs must match exact");
        assert_eq!(sa.structural, sb.structural);

        let rs_fields = "    pub path: String,\n    pub line: u32,\n    pub text: String,\n    pub score: f64,\n    pub kind: String,\n    pub owner: String,\n    pub depth: usize,\n    pub label: String,\n";
        let rs_a = format!("struct Alpha {{\n{rs_fields}}}\n");
        let rs_b = format!("pub struct Beta {{\n{rs_fields}}}\n");
        let rsa = sig("a.rs", &rs_a, "Alpha").expect("rust Alpha signed");
        let rsb = sig("b.rs", &rs_b, "Beta").expect("rust Beta signed");
        assert_eq!(
            rsa.exact, rsb.exact,
            "renamed Rust structs must match exact"
        );
        assert_eq!(rsa.structural, rsb.structural);
    }

    #[test]
    fn different_ast_nesting_shapes_produce_distinct_hashes() {
        // Same pre-order node kinds and leaf tokens, different nesting of
        // parenthesized binary expressions: `((a + b) + c)` vs `(a + (b + c))`.
        let left_nested = r#"
def eval_left(a, b, c, d, e, f):
    x1 = (a + b) + c
    x2 = (b + c) + d
    x3 = (c + d) + e
    x4 = (d + e) + f
    return x1 + x2 + x3 + x4
"#;
        let right_nested = r#"
def eval_right(a, b, c, d, e, f):
    x1 = a + (b + c)
    x2 = b + (c + d)
    x3 = c + (d + e)
    x4 = d + (e + f)
    return x1 + x2 + x3 + x4
"#;
        let sl = sig("l.py", left_nested, "eval_left").expect("left signed");
        let sr = sig("r.py", right_nested, "eval_right").expect("right signed");
        assert_ne!(
            sl.structural, sr.structural,
            "different AST nesting shapes collapsed to the same structural hash"
        );
        assert_ne!(
            sl.exact, sr.exact,
            "different AST nesting shapes collapsed to the same exact hash"
        );
    }

    #[test]
    fn extracts_compound_sub_function_blocks_above_floor_and_caps_count() {
        let src = r#"
def handle_request(rows, rate, extra):
    header = extra.strip()
    total = 0
    for row in rows:
        if row.active:
            total += row.amount * rate
            total += row.bonus * rate
        else:
            total -= row.penalty * rate
    return total + len(header)
"#;
        let extraction = extract_file("handler.py", src);
        let for_blocks: Vec<_> = extraction
            .clone_blocks
            .iter()
            .filter(|b| b.block_kind == "for_statement")
            .collect();
        assert_eq!(
            for_blocks.len(),
            1,
            "expected the 40+-node for_statement block to be extracted: {:?}",
            extraction.clone_blocks
        );
        assert_eq!(for_blocks[0].owner_name, "handle_request");
        assert!(for_blocks[0].nodes >= MIN_SIGNATURE_NODES);
        assert!(for_blocks[0].sketch.is_some());

        // Deeply repeated loops in one function must be capped at
        // MAX_CLONE_BLOCKS_PER_SYMBOL.
        let mut many_loops = String::from("def huge(rows, rate):\n    total = 0\n");
        for i in 0..(MAX_CLONE_BLOCKS_PER_SYMBOL + 10) {
            many_loops.push_str(&format!(
                "    for r{i} in rows:\n        if r{i}.active:\n            total += r{i}.amount * rate + {i}\n        else:\n            total -= r{i}.penalty * rate + {i}\n"
            ));
        }
        many_loops.push_str("    return total\n");
        let capped = extract_file("huge.py", &many_loops);
        assert!(
            capped.clone_blocks.len() <= MAX_CLONE_BLOCKS_PER_SYMBOL,
            "expected at most {MAX_CLONE_BLOCKS_PER_SYMBOL} blocks, got {}",
            capped.clone_blocks.len()
        );
    }

    #[test]
    fn a_signature_records_the_weight_behind_it() {
        let s = sig(
            "a.py",
            &format!("def compute(rows, rate):{BODY}"),
            "compute",
        )
        .expect("signed");
        assert!(
            s.nodes >= MIN_SIGNATURE_NODES,
            "a signature was emitted below the floor: {} nodes",
            s.nodes
        );
    }

    /// The floor is a measured boundary, not a preference. A grammar upgrade
    /// that changes how many nodes a body costs can move accessors back above
    /// it, and the first symptom would be a clone report full of getters. This
    /// pins both sides of the gap the constant was chosen to sit in.
    #[test]
    fn the_floor_separates_accessors_from_real_bodies() {
        let accessors: &[(&str, &str, &str)] = &[
            ("a.py", "def name(self):\n    return self._name\n", "name"),
            (
                "a.go",
                "package p\nfunc (t T) Name() string { return t.name }\n",
                "Name",
            ),
            (
                "a.ts",
                "class C { get name(): string { return this._name; } }\n",
                "name",
            ),
            (
                "a.rs",
                "impl T { pub fn name(&self) -> &str { &self.name } }\n",
                "name",
            ),
        ];
        for (path, src, name) in accessors {
            assert!(
                sig(path, src, name).is_none(),
                "{path}: an accessor was signed; the floor no longer excludes them"
            );
        }

        let bodies: &[(&str, &str, &str)] = &[
            (
                "b.py",
                "def run(self, x):\n    if x is None:\n        return None\n    y = self.prep(x)\n    return self._inner.run(y)\n",
                "run",
            ),
            (
                "b.go",
                "package p\nfunc Load(p string) ([]byte, error) {\n\tb, err := os.ReadFile(p)\n\tif err != nil {\n\t\treturn nil, err\n\t}\n\treturn b, nil\n}\n",
                "Load",
            ),
            (
                "b.rs",
                "fn load(p: &Path) -> Result<Vec<u8>> {\n    let b = std::fs::read(p)?;\n    if b.is_empty() {\n        return Err(Error::Empty);\n    }\n    Ok(b)\n}\n",
                "load",
            ),
        ];
        for (path, src, name) in bodies {
            assert!(
                sig(path, src, name).is_some(),
                "{path}: a real multi-statement body fell below the floor"
            );
        }
    }

    #[test]
    fn unparsed_languages_carry_no_signature() {
        // The regex fallback recovers declarations, not bodies. Claiming a body
        // signature for one would assert an identity nothing computed.
        let extraction = extract_file(
            "api.proto",
            "package llm;\nmessage Req {\n  string a = 1;\n}\n",
        );
        assert!(
            extraction
                .symbols
                .iter()
                .all(|s| s.body_signature.is_none()),
            "the regex fallback emitted a body signature"
        );
    }
}
