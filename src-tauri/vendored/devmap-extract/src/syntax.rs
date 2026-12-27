//! The syntax tree every pass reads: tree-sitter's visible nodes, flattened.
//!
//! tree-sitter answers `parent`, `children`, `child_by_field_name` and `kind`
//! by re-walking its own nested representation across FFI, and `kind` checks
//! the name's UTF-8 every time. Extraction asks those questions from dozens of
//! independent passes, and asking cost several times what parsing did. One
//! cursor walk copies the answers into a preorder array, after which each is an
//! index or an array read.
//!
//! [`Node`] and [`TreeCursor`] keep tree-sitter's names and signatures, so a
//! rule reads the same as it would against the binding. Where the flat form
//! cannot reproduce tree-sitter's answer (an overlapping field, a zero-width
//! byte range), the question goes to the native tree, which [`Tree`] keeps.

use std::hash::{BuildHasherDefault, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::RwLock;

use tree_sitter::Language;

/// Nodes copied between clock reads while a tree is flattened.
const FLATTEN_CHECK_STRIDE: usize = 4_096;

const NAMED: u8 = 1 << 0;
const EXTRA: u8 = 1 << 1;
const MISSING: u8 = 1 << 2;
const ERROR: u8 = 1 << 3;
const HAS_ERROR: u8 = 1 << 4;
/// A visible alias of a hidden rule, whose fields its parent also answers for.
/// See [`DEFAULT_ALIASES`].
const LENDS_FIELDS: u8 = 1 << 5;
/// See [`crate::treesitter::is_callable_kind`], asked of every ancestor of every
/// use, so answered once per kind.
const CALLABLE: u8 = 1 << 6;

/// "No previous sibling" and "no parent". Index 0 is the root, which is
/// neither, so zero is free to mean absent.
const NONE: u32 = 0;

#[derive(Clone)]
struct Record {
    start: u32,
    end: u32,
    parent: u32,
    prev_sibling: u32,
    /// One past this node's last descendant. A node's first child is the next
    /// index, and its next sibling is this one, when either exists.
    subtree_end: u32,
    /// What `kind_id` reports.
    kind: u16,
    /// Index into [`Grammar::kinds`] of what `kind` reports: `kind` itself but
    /// for errors and [`Grammar::misnamed`].
    name: u16,
    /// The field the cursor names this node by, or 0.
    field: u16,
    flags: u8,
    children: u32,
    named_children: u32,
    /// The [`field_bit`]s of its children, and [`LENDER`] when one of them is
    /// marked [`LENDS_FIELDS`]. A list can have a child for every line of the
    /// file, and is asked for a field it does not have by each of them.
    child_fields: u64,
}

/// See [`Record::child_fields`].
const LENDER: u64 = 1 << 63;

/// A field's bit. Two can share one, which costs a look at the children.
const fn field_bit(field: u16) -> u64 {
    match field {
        0 => 0,
        field => 1 << (field % 63),
    }
}

/// Fast non-cryptographic hasher for [`Node::id`] and `(usize, usize)` spans.
///
/// Neither is chosen by a file's author in a way that matters: ids are a
/// serial and an index, spans are bounded by the file. A 64-bit Fibonacci
/// multiply plus high-to-low xorshift mixes entropy into both the low bucket
/// bits and the top 7 H2 tag bits used by `hashbrown`'s SwissTable.
#[derive(Default)]
pub(crate) struct NodeIdHasher(u64);

impl Hasher for NodeIdHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }

    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let mut h = self.0;
        for &b in bytes {
            h = h.wrapping_mul(0x517cc1b727220a95).wrapping_add(b as u64);
        }
        self.0 = h;
    }

    #[inline]
    fn write_u64(&mut self, i: u64) {
        let mut h = (self.0 ^ i).wrapping_mul(0x517cc1b727220a95);
        h ^= h >> 32;
        self.0 = h;
    }

    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.write_u64(i as u64);
    }
}

pub(crate) type NodeIdBuildHasher = BuildHasherDefault<NodeIdHasher>;

/// Names of one grammar, resolved once per process.
struct Grammar {
    language: Language,
    kinds: Vec<&'static str>,
    /// `(name, id)`, reached through `field_slots`.
    fields: Vec<(&'static str, u16)>,
    /// Open-addressed index into `fields`, 1-based; 0 is empty.
    field_slots: Vec<u16>,
    /// By field id: the inner fields that can hide it. See [`FIELD_OVERLAPS`].
    overlaps: Vec<Vec<u16>>,
    /// By field id. See [`SUPERTYPE_FIELDS`].
    supertype_fields: Vec<bool>,
    /// By field id. See [`LENT_FIELDS`].
    lent_fields: Vec<bool>,
    /// `(reported, own)`: symbols reported under another symbol's id though the
    /// names differ. Scala's `(` is reported as the symbol named `arguments`.
    misnamed: Vec<(u16, u16)>,
    /// By kind id. See [`DEFAULT_ALIASES`].
    default_aliases: Vec<bool>,
    /// By index into `kinds`.
    callable: Vec<bool>,
}

/// Fields a grammar can put on a child that already carries another field.
///
/// A production may name a *hidden* child: `child_by_field_name` then answers
/// with that child's first visible node. When the node has a field of its own
/// inside the hidden one, a cursor reports only the inner name, so the flat
/// form does not know the outer one is there. `(kinds of grammar, outer,
/// inner)`; [`Node::child_by_field_name`] asks the native tree when it meets
/// an inner field while looking for the outer.
///
/// Read off the `ts_field_map_entries` of the linked grammars.
/// `the_overlap_table_matches_the_linked_grammars` re-derives it from their
/// sources, so a grammar bump that adds one fails there.
pub(crate) const FIELD_OVERLAPS: &[(&str, &str, &[&str])] = &[
    ("c", "declarator", &["parameters"]),
    ("objc", "declarator", &["parameters"]),
    ("erlang", "desc", &["atom", "comment"]),
    ("lua", "local_declaration", &["body", "name", "parameters"]),
    (
        "lua",
        "global_declaration",
        &["attribute", "body", "name", "parameters"],
    ),
    ("luau", "local_declaration", &["body", "name", "parameters"]),
    ("python", "body", &["alternative"]),
    ("ruby", "operand", &["left", "operator", "right"]),
    ("scala", "return_type", &["arguments", "body", "extra"]),
    ("scala", "type", &["arguments"]),
    ("scala", "extra", &["arguments"]),
    ("scala", "body", &["capture_set", "return_type"]),
    ("sql", "type", &["custom_type"]),
    ("sql", "left", &["name"]),
    ("swift", "target", &["element"]),
    ("swift", "name", &["bound_identifier"]),
    ("swift", "type", &["name"]),
    ("swift", "element", &["name"]),
    ("swift", "condition", &["bound_identifier", "name"]),
    ("swift", "return_type", &["name"]),
    ("swift", "value", &["name"]),
    ("swift", "must_inherit", &["name"]),
    ("swift", "default_value", &["name"]),
    ("swift", "key", &["name"]),
    ("swift", "error", &["bound_identifier", "name"]),
    ("swift", "item", &["bound_identifier", "name"]),
    ("swift", "inherits_from", &["name"]),
    ("swift", "must_equal", &["name"]),
    ("typescript", "function", &["index", "object", "property"]),
    (
        "typescript",
        "object",
        &["arguments", "function", "index", "property"],
    ),
    ("tsx", "function", &["index", "object", "property"]),
    (
        "tsx",
        "object",
        &["arguments", "function", "index", "property"],
    ),
    ("liquid", "iteration", &["item"]),
    ("liquid", "with", &["item"]),
];

/// Kinds that are a hidden rule under the one name every use of it is given.
///
/// A parent inherits a hidden child's fields, and keeps them when the child is
/// aliased to something visible: python's `match_statement` answers
/// `alternative` with the first `case_clause` of its `block`, because that
/// block is the hidden `_match_block`. Such a child usually shows, as its
/// grammar symbol is not the symbol of the kind it reports. When every use of
/// the hidden rule has the same alias the generator gives the rule's own symbol
/// that name, and only this list tells.
///
/// Read off `ts_symbol_names` of the linked grammars and held to them by
/// `the_default_alias_table_matches_the_linked_grammars`.
pub(crate) const DEFAULT_ALIASES: &[(&str, &[&str])] = &[
    ("dart", &["annotation"]),
    ("java", &["multiline_string_fragment"]),
    (
        "lua",
        &[
            "attribute",
            "block",
            "expression_list",
            "implicit_variable_declaration",
            "variable_list",
        ],
    ),
    (
        "luau",
        &["attribute", "block", "expression_list", "variable_list"],
    ),
    ("php", &["const_element", "subscript_expression"]),
    ("python", &["is not", "not in"]),
    ("scala", &["end_marker", "structural_type"]),
    ("solidity", &["return_parameter"]),
    (
        "svelte",
        &[
            "block_end_tag",
            "block_start_tag",
            "block_tag",
            "expression_tag",
        ],
    ),
    ("swift", &["pattern"]),
];

/// The fields of the hidden rules a grammar aliases to something visible: the
/// only ones a child marked [`LENDS_FIELDS`] can lend its parent. A grammar not
/// named here lends none.
///
/// Held to the grammars' rules by `the_lent_field_table_matches_the_linked_grammars`.
pub(crate) const LENT_FIELDS: &[(&str, &[&str])] = &[
    (
        "shell",
        &[
            "alternative",
            "condition",
            "consequence",
            "left",
            "name",
            "operator",
            "right",
            "value",
        ],
    ),
    ("c", &["body", "declarator", "parameters", "type"]),
    ("csharp", &["arguments", "function", "name"]),
    (
        "cpp",
        &["declarator", "left", "operator", "parameters", "right"],
    ),
    (
        "cuda",
        &["declarator", "left", "operator", "parameters", "right"],
    ),
    ("dart", &["name"]),
    (
        "lua",
        &[
            "attribute",
            "body",
            "field",
            "global_declaration",
            "local_declaration",
            "method",
            "name",
            "operator",
            "parameters",
            "table",
            "value",
        ],
    ),
    (
        "luau",
        &[
            "attribute",
            "body",
            "field",
            "local_declaration",
            "method",
            "name",
            "parameters",
            "table",
            "value",
        ],
    ),
    ("nix", &["expression"]),
    ("objc", &["body", "declarator", "parameters", "type"]),
    ("php", &["attributes", "name", "object", "scope", "type"]),
    ("python", &["alternative"]),
    (
        "ruby",
        &[
            "begin", "end", "left", "method", "name", "operand", "operator", "receiver", "right",
            "scope",
        ],
    ),
    ("scala", &["body", "name", "parameters", "pattern", "value"]),
    (
        "sql",
        &[
            "column",
            "expression",
            "function",
            "name",
            "opclass",
            "opclass_parameters",
        ],
    ),
    ("solidity", &["location", "type"]),
    ("svelte", &["tag"]),
    (
        "swift",
        &[
            "body",
            "bound_identifier",
            "computed_value",
            "declaration_kind",
            "default_value",
            "element",
            "name",
            "return_type",
            "value",
        ],
    ),
    (
        "typescript",
        &[
            "argument",
            "arguments",
            "function",
            "index",
            "object",
            "operator",
            "property",
            "type_arguments",
        ],
    ),
    (
        "tsx",
        &[
            "argument",
            "arguments",
            "function",
            "index",
            "object",
            "operator",
            "property",
            "type_arguments",
        ],
    ),
    (
        "liquid",
        &[
            "alternative",
            "body",
            "condition",
            "conditions",
            "consequence",
            "item",
            "iterator",
            "modifier",
            "parameters",
            "receiver",
            "type",
            "value",
            "variable",
        ],
    ),
];

/// Fields written on the choices of a *supertype* rule.
///
/// A supertype is hidden in the tree but was not when the generator worked out
/// what its parents inherit, so `child_by_field_name` on a parent does not
/// answer for them and a cursor does. These always ask the native tree.
///
/// `the_supertype_field_table_matches_the_linked_grammars` re-derives it from
/// the grammars' rules.
pub(crate) const SUPERTYPE_FIELDS: &[(&str, &[&str])] = &[
    ("lua", &["global_declaration", "local_declaration"]),
    ("luau", &["local_declaration"]),
];

impl Grammar {
    fn build(language: &Language) -> Self {
        let own_kinds = language.node_kind_count() as u16;
        let kinds: Vec<&'static str> = (0..own_kinds)
            .map(|id| language.node_kind_for_id(id).unwrap_or(""))
            // The two symbols tree-sitter defines outside every grammar.
            .chain(["ERROR", "_ERROR"])
            .collect();
        let fields: Vec<(&'static str, u16)> = (1..=language.field_count() as u16)
            .map(|id| (language.field_name_for_id(id).unwrap_or(""), id))
            .collect();
        let mut field_slots = vec![0u16; (fields.len() * 4).next_power_of_two().max(4)];
        for (at, (name, _)) in fields.iter().enumerate() {
            let mut slot = field_slot(name, field_slots.len());
            while field_slots[slot] != 0 {
                slot = (slot + 1) & (field_slots.len() - 1);
            }
            field_slots[slot] = at as u16 + 1;
        }
        let misnamed = (0..own_kinds)
            .map(|own| {
                let named = language.node_kind_is_named(own);
                (language.id_for_node_kind(kinds[own as usize], named), own)
            })
            .filter(|&(reported, own)| {
                language.node_kind_is_visible(own)
                    && kinds.get(reported as usize) != Some(&kinds[own as usize])
            })
            .collect();
        let callable = kinds
            .iter()
            .map(|kind| crate::treesitter::is_callable_kind(kind))
            .collect();
        let mut grammar = Grammar {
            language: language.clone(),
            kinds,
            fields,
            field_slots,
            misnamed,
            overlaps: Vec::new(),
            supertype_fields: Vec::new(),
            lent_fields: Vec::new(),
            default_aliases: Vec::new(),
            callable,
        };
        let is_linked = |key: &str| {
            let linked = crate::treesitter::grammar_for(key);
            linked.is_some_and(|(_, linked)| linked == *language)
        };
        grammar.overlaps = vec![Vec::new(); grammar.fields.len() + 1];
        for (_, outer, inner) in FIELD_OVERLAPS.iter().filter(|(key, ..)| is_linked(key)) {
            let inner = inner.iter().map(|name| grammar.field_id(name)).collect();
            let outer = grammar.field_id(outer) as usize;
            grammar.overlaps[outer] = inner;
        }
        let marked = |table: &[(&str, &[&str])]| {
            let mut marked = vec![false; grammar.fields.len() + 1];
            for (_, fields) in table.iter().filter(|(key, _)| is_linked(key)) {
                for field in *fields {
                    marked[grammar.field_id(field) as usize] = true;
                }
            }
            marked
        };
        let (supertype, lent) = (marked(SUPERTYPE_FIELDS), marked(LENT_FIELDS));
        grammar.supertype_fields = supertype;
        grammar.lent_fields = lent;
        grammar.default_aliases = vec![false; grammar.kinds.len()];
        for (_, kinds) in DEFAULT_ALIASES.iter().filter(|(key, _)| is_linked(key)) {
            for (aliased, kind) in grammar.default_aliases.iter_mut().zip(&grammar.kinds) {
                *aliased |= kinds.contains(kind);
            }
        }
        grammar
    }

    /// The id of field `name`, or 0 when this grammar has no such field.
    #[inline]
    fn field_id(&self, name: &str) -> u16 {
        let mut slot = field_slot(name, self.field_slots.len());
        loop {
            match self.field_slots[slot] {
                0 => return 0,
                entry => {
                    let (known, id) = self.fields[entry as usize - 1];
                    if known == name {
                        return id;
                    }
                }
            }
            slot = (slot + 1) & (self.field_slots.len() - 1);
        }
    }

    /// Where symbol `id` sits in `kinds`.
    #[inline]
    fn kind_slot(&self, id: u16) -> u16 {
        let own_kinds = self.kinds.len() as u16 - 2;
        match id {
            id if id < own_kinds => id,
            u16::MAX => own_kinds,
            _ => own_kinds + 1,
        }
    }
}

#[inline]
fn field_slot(name: &str, slots: usize) -> usize {
    let bytes = name.as_bytes();
    let (first, last) = match bytes {
        [] => (0, 0),
        [first, .., last] => (*first as usize, *last as usize),
        [only] => (*only as usize, *only as usize),
    };
    (bytes.len() * 5 + first * 3 + last) & (slots - 1)
}

/// The process-wide [`Grammar`] for `language`.
///
/// Leaked on purpose: a linked grammar is itself `'static`, so there are at
/// most as many of these as there are grammars.
fn grammar_of(language: &Language) -> &'static Grammar {
    static GRAMMARS: RwLock<Vec<&'static Grammar>> = RwLock::new(Vec::new());
    let find = |known: &[&'static Grammar]| {
        let mut known = known.iter().copied();
        known.find(|grammar| grammar.language == *language)
    };
    let known = GRAMMARS.read().unwrap_or_else(|held| held.into_inner());
    if let Some(grammar) = find(&known) {
        return grammar;
    }
    drop(known);
    let built = Grammar::build(language);
    let mut known = GRAMMARS.write().unwrap_or_else(|held| held.into_inner());
    if let Some(grammar) = find(&known) {
        return grammar;
    }
    let grammar: &'static Grammar = Box::leak(Box::new(built));
    known.push(grammar);
    grammar
}

#[cfg(test)]
thread_local! {
    /// Questions the flat form handed back to tree-sitter on this thread.
    pub(crate) static NATIVE_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// Children stepped over on this thread.
    static CHILD_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// A parsed file or fragment: tree-sitter's tree and its flat copy.
#[derive(Clone)]
pub struct Tree {
    native: tree_sitter::Tree,
    records: Vec<Record>,
    grammar: &'static Grammar,
    /// Never reused in this process, unlike the addresses tree-sitter
    /// identifies nodes by, so an id cached for one tree cannot name a node of
    /// a later one.
    serial: u64,
}

impl Tree {
    /// Flatten `native`.
    ///
    /// Held to the clock of the extraction it is part of: past the deadline it
    /// stops and latches the overrun, so the file is refused and nothing read
    /// from the short copy is published.
    pub fn new(native: tree_sitter::Tree) -> Self {
        static SERIAL: AtomicU64 = AtomicU64::new(1);
        let grammar = grammar_of(&native.language());
        let records = flatten(&native, grammar);
        Tree {
            native,
            records,
            grammar,
            serial: SERIAL.fetch_add(1, Ordering::Relaxed) << 32,
        }
    }

    pub fn root_node(&self) -> Node<'_> {
        Node {
            tree: self,
            index: 0,
        }
    }

    /// tree-sitter's own tree, for code outside this crate that takes one.
    pub(crate) fn native(&self) -> &tree_sitter::Tree {
        &self.native
    }

    fn native_node(&self, index: u32) -> tree_sitter::Node<'_> {
        #[cfg(test)]
        NATIVE_READS.with(|count| count.set(count.get() + 1));
        let mut cursor = self.native.walk();
        cursor.goto_descendant(index as usize);
        cursor.node()
    }

    /// The deepest record at or under `from` that starts by `start`. Records
    /// are in preorder, so their starts never decrease.
    fn last_starting_by(&self, from: u32, start: u32) -> u32 {
        let subtree = from as usize..self.records[from as usize].subtree_end as usize;
        let starting = self.records[subtree].partition_point(|record| record.start <= start);
        from + (starting as u32).saturating_sub(1)
    }

    /// The record of `wanted`, which lies at or under `from`.
    fn index_of(&self, from: u32, wanted: tree_sitter::Node<'_>) -> Option<u32> {
        let (start, end) = (wanted.start_byte() as u32, wanted.end_byte() as u32);
        let kind = wanted.kind_id();
        let same = |at: u32| {
            let record = &self.records[at as usize];
            (record.start, record.end, record.kind) == (start, end, kind)
        };
        if start < end {
            // Every record from `wanted` to the last one starting by its start
            // is inside it, so it is that record or an ancestor of it.
            let mut at = self.last_starting_by(from, start);
            while at > from && !same(at) {
                at = self.records[at as usize].parent;
            }
            // Usually alone on this path with its span and kind.
            let parent = self.records[at as usize].parent;
            if same(at) && (at == from || !same(parent)) {
                return Some(at);
            }
        }
        let first = match start {
            0 => from,
            start => self.last_starting_by(from, start - 1),
        };
        (first..=self.last_starting_by(from, start))
            .find(|&at| same(at) && self.native_node(at).id() == wanted.id())
    }
}

fn flatten(tree: &tree_sitter::Tree, grammar: &Grammar) -> Vec<Record> {
    let root = tree.root_node();
    // A missing token or an error costs every ancestor, so a clean root means
    // there is no such flag to read below it.
    let has_error = root.has_error();
    let mut records: Vec<Record> = Vec::with_capacity(root.descendant_count());
    let mut ancestors: Vec<u32> = Vec::with_capacity(64);
    let mut prev_sibling = NONE;
    let mut cursor = root.walk();
    'walk: loop {
        let index = records.len() as u32;
        if records.len() % FLATTEN_CHECK_STRIDE == FLATTEN_CHECK_STRIDE - 1
            && crate::treesitter::walk_deadline_passed()
        {
            break;
        }
        let node = cursor.node();
        let kind = node.kind_id();
        let own = |&(reported, own): &(u16, u16)| (reported, own) == (kind, node.grammar_id());
        let name = if grammar.misnamed.iter().any(own) {
            node.grammar_id()
        } else {
            kind
        };
        let mut flags = 0;
        for (flag, set) in [(NAMED, node.is_named()), (EXTRA, node.is_extra())] {
            flags |= if set { flag } else { 0 };
        }
        if has_error {
            for (flag, set) in [
                (MISSING, node.is_missing()),
                (ERROR, node.is_error()),
                (HAS_ERROR, node.has_error()),
            ] {
                flags |= if set { flag } else { 0 };
            }
        }
        let name = grammar.kind_slot(name);
        let field = cursor.field_id().map_or(0, |id| id.get());
        if let Some(&parent) = ancestors.last() {
            let parent = &mut records[parent as usize];
            parent.children += 1;
            parent.named_children += u32::from(flags & NAMED != 0);
            parent.child_fields |= field_bit(field);
        }
        if grammar.callable[name as usize] {
            flags |= CALLABLE;
        }
        records.push(Record {
            start: node.start_byte() as u32,
            end: node.end_byte() as u32,
            parent: ancestors.last().copied().unwrap_or(NONE),
            prev_sibling,
            subtree_end: index + 1,
            kind,
            name,
            field,
            flags,
            children: 0,
            named_children: 0,
            child_fields: 0,
        });
        if cursor.goto_first_child() {
            let aliases = &grammar.default_aliases;
            if node.grammar_id() != kind || aliases.get(kind as usize) == Some(&true) {
                records[index as usize].flags |= LENDS_FIELDS;
                if let Some(&parent) = ancestors.last() {
                    records[parent as usize].child_fields |= LENDER;
                }
            }
            ancestors.push(index);
            prev_sibling = NONE;
            continue;
        }
        let mut left = index;
        loop {
            if cursor.goto_next_sibling() {
                prev_sibling = left;
                break;
            }
            if !cursor.goto_parent() {
                break 'walk;
            }
            left = ancestors.pop().unwrap_or(0);
            records[left as usize].subtree_end = records.len() as u32;
        }
    }
    let end = records.len() as u32;
    for ancestor in ancestors {
        records[ancestor as usize].subtree_end = end;
    }
    records
}

/// One visible node. Two words, `Copy`, borrowed from its [`Tree`].
#[derive(Clone, Copy)]
pub struct Node<'tree> {
    tree: &'tree Tree,
    index: u32,
}

impl PartialEq for Node<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.id() == other.id()
    }
}

impl Eq for Node<'_> {}

impl std::fmt::Debug for Node<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{{Node {} {:?}}}", self.kind(), self.byte_range())
    }
}

impl<'tree> Node<'tree> {
    #[inline]
    fn record(&self) -> &'tree Record {
        &self.tree.records[self.index as usize]
    }

    #[inline]
    fn at(&self, index: u32) -> Self {
        Node {
            tree: self.tree,
            index,
        }
    }

    #[inline]
    fn flag(&self, flag: u8) -> bool {
        self.record().flags & flag != 0
    }

    /// Unique in this process, for as long as it runs.
    #[inline]
    pub fn id(&self) -> u64 {
        self.tree.serial | u64::from(self.index)
    }

    /// Whether this node's kind is a callable's, in any grammar.
    #[inline]
    pub(crate) fn is_callable(&self) -> bool {
        self.flag(CALLABLE)
    }

    /// Unique to this node's tree in this process, and never zero.
    #[inline]
    pub(crate) fn tree_id(&self) -> u64 {
        self.tree.serial
    }

    #[inline]
    pub fn kind(&self) -> &'static str {
        self.tree.grammar.kinds[self.record().name as usize]
    }

    /// Every kind name of this node's grammar. See [`Node::kind_slot`].
    pub(crate) fn kinds(&self) -> &'static [&'static str] {
        &self.tree.grammar.kinds
    }

    /// Where [`Node::kind`] sits in [`Node::kinds`], for tables by kind.
    #[inline]
    pub(crate) fn kind_slot(&self) -> usize {
        self.record().name as usize
    }

    #[inline]
    pub fn kind_id(&self) -> u16 {
        self.record().kind
    }

    pub fn language(&self) -> tree_sitter::LanguageRef<'tree> {
        self.tree.native.language()
    }

    #[inline]
    pub fn start_byte(&self) -> usize {
        self.record().start as usize
    }

    #[inline]
    pub fn end_byte(&self) -> usize {
        self.record().end as usize
    }

    #[inline]
    pub fn byte_range(&self) -> std::ops::Range<usize> {
        let record = self.record();
        record.start as usize..record.end as usize
    }

    /// Row and column, which only a few rules want, so they are not copied.
    pub fn start_position(&self) -> tree_sitter::Point {
        self.tree.native_node(self.index).start_position()
    }

    /// This node's text, or `None` when its span is not one of `source`'s.
    #[inline]
    pub fn text<'source>(&self, source: &'source str) -> Option<&'source str> {
        source.get(self.byte_range())
    }

    #[inline]
    pub fn is_named(&self) -> bool {
        self.flag(NAMED)
    }

    #[inline]
    pub fn is_extra(&self) -> bool {
        self.flag(EXTRA)
    }

    #[inline]
    pub fn is_missing(&self) -> bool {
        self.flag(MISSING)
    }

    #[inline]
    pub fn is_error(&self) -> bool {
        self.flag(ERROR)
    }

    #[inline]
    pub fn has_error(&self) -> bool {
        self.flag(HAS_ERROR)
    }

    /// Position in document order; a subtree is the run of
    /// [`Node::descendant_count`] positions from its root's.
    #[inline]
    pub(crate) fn position(&self) -> usize {
        self.index as usize
    }

    /// Nodes in this subtree, this one included.
    #[inline]
    pub fn descendant_count(&self) -> usize {
        (self.record().subtree_end - self.index) as usize
    }

    #[inline]
    pub fn parent(&self) -> Option<Self> {
        (self.index != 0).then(|| self.at(self.record().parent))
    }

    #[inline]
    pub fn prev_sibling(&self) -> Option<Self> {
        let previous = self.record().prev_sibling;
        (previous != NONE).then(|| self.at(previous))
    }

    pub fn prev_named_sibling(&self) -> Option<Self> {
        let mut sibling = self.prev_sibling();
        while let Some(candidate) = sibling {
            if candidate.is_named() {
                return Some(candidate);
            }
            sibling = candidate.prev_sibling();
        }
        None
    }

    /// The next sibling that ends past this node.
    ///
    /// tree-sitter steps over a zero-width sibling at this node's end, and so
    /// does this; a cursor does not.
    pub fn next_sibling(&self) -> Option<Self> {
        let end = self.record().end;
        let mut sibling = self.following();
        while let Some(candidate) = sibling {
            if candidate.record().end > end {
                return Some(candidate);
            }
            sibling = candidate.following();
        }
        None
    }

    /// The next node under the same parent, whatever its width.
    #[inline]
    fn following(&self) -> Option<Self> {
        if self.index == 0 {
            return None;
        }
        let record = self.record();
        let last = self.tree.records[record.parent as usize].subtree_end;
        (record.subtree_end < last).then(|| self.at(record.subtree_end))
    }

    #[inline]
    fn every_child(&self) -> Children<'tree> {
        Children {
            tree: self.tree,
            next: self.index + 1,
            end: self.record().subtree_end,
            named: false,
        }
    }

    #[inline]
    pub fn child_count(&self) -> usize {
        self.record().children as usize
    }

    #[inline]
    pub fn named_child_count(&self) -> usize {
        self.record().named_children as usize
    }

    #[inline]
    pub fn child(&self, position: u32) -> Option<Self> {
        self.every_child().nth(position as usize)
    }

    #[inline]
    pub fn named_child(&self, position: u32) -> Option<Self> {
        self.every_child()
            .filter(Node::is_named)
            .nth(position as usize)
    }

    /// Every child in order. The cursor is tree-sitter's signature; nothing is
    /// read from it.
    #[inline]
    pub fn children(&self, _cursor: &mut TreeCursor<'tree>) -> Children<'tree> {
        self.every_child()
    }

    /// Every named child in order. See [`Node::children`] for the cursor.
    #[inline]
    pub fn named_children(&self, _cursor: &mut TreeCursor<'tree>) -> Children<'tree> {
        Children {
            named: true,
            ..self.every_child()
        }
    }

    pub fn children_by_field_name(
        &self,
        name: &str,
        _cursor: &mut TreeCursor<'tree>,
    ) -> impl Iterator<Item = Node<'tree>> + use<'tree> {
        let field = self.tree.grammar.field_id(name);
        self.every_child()
            .filter(move |child| field != 0 && child.record().field == field)
    }

    pub fn child_by_field_name(&self, name: &str) -> Option<Self> {
        // An error node has no production, so it inherits no field from the
        // hidden rules it swallowed, though a cursor names their children's.
        if self.record().subtree_end == self.index + 1 || self.is_error() {
            return None;
        }
        let grammar = self.tree.grammar;
        let field = grammar.field_id(name);
        if field == 0 {
            return None;
        }
        if grammar.supertype_fields[field as usize] {
            return self.native_child_by_field_name(name);
        }
        let inner = &grammar.overlaps[field as usize];
        let (lent, lender) = if grammar.lent_fields[field as usize] {
            (LENDS_FIELDS, LENDER)
        } else {
            (0, 0)
        };
        let answers = inner
            .iter()
            .fold(field_bit(field) | lender, |bits, &field| {
                bits | field_bit(field)
            });
        if self.record().child_fields & answers == 0 {
            return None;
        }
        for child in self.every_child() {
            let record = child.record();
            if record.field == field {
                return Some(child);
            }
            if record.flags & lent != 0 || (record.field != 0 && inner.contains(&record.field)) {
                return self.native_child_by_field_name(name);
            }
        }
        None
    }

    fn native_child_by_field_name(&self, name: &str) -> Option<Self> {
        let native = self
            .tree
            .native_node(self.index)
            .child_by_field_name(name)?;
        let index = self.tree.index_of(self.index, native)?;
        Some(self.at(index))
    }

    pub fn field_name_for_child(&self, position: u32) -> Option<&'static str> {
        self.child(position)?.field_name()
    }

    /// The field this node's parent knows it by.
    #[inline]
    pub fn field_name(&self) -> Option<&'static str> {
        let field = self.record().field;
        (field != 0).then(|| self.tree.grammar.fields[field as usize - 1].0)
    }

    /// The smallest node spanning `start..end`.
    pub fn descendant_for_byte_range(&self, start: usize, end: usize) -> Option<Self> {
        if start > end {
            return None;
        }
        if start == end {
            // A zero-width range can land on a zero-width *hidden* token, which
            // stops tree-sitter there. The flat form does not hold those.
            let native = self
                .tree
                .native_node(self.index)
                .descendant_for_byte_range(start, end)?;
            return self
                .tree
                .index_of(self.index, native)
                .map(|index| self.at(index));
        }
        // Siblings do not overlap, so one path holds the range, and the last
        // record starting by its start is on it.
        let (start, end) = (start as u32, end as u32);
        let mut at = self.tree.last_starting_by(self.index, start);
        while at > self.index && self.tree.records[at as usize].end < end {
            at = self.tree.records[at as usize].parent;
        }
        Some(self.at(at))
    }

    #[inline]
    pub fn walk(&self) -> TreeCursor<'tree> {
        TreeCursor {
            tree: self.tree,
            root: self.index,
            at: self.index,
        }
    }
}

/// The children of one node, in order.
#[derive(Clone)]
pub struct Children<'tree> {
    tree: &'tree Tree,
    next: u32,
    end: u32,
    named: bool,
}

impl<'tree> Iterator for Children<'tree> {
    type Item = Node<'tree>;

    #[inline]
    fn next(&mut self) -> Option<Node<'tree>> {
        while self.next < self.end {
            let node = Node {
                tree: self.tree,
                index: self.next,
            };
            #[cfg(test)]
            CHILD_READS.with(|count| count.set(count.get() + 1));
            let record = node.record();
            self.next = record.subtree_end;
            if !self.named || record.flags & NAMED != 0 {
                return Some(node);
            }
        }
        None
    }
}

/// A position under the node it was made from, which it never leaves.
#[derive(Clone)]
pub struct TreeCursor<'tree> {
    tree: &'tree Tree,
    root: u32,
    at: u32,
}

impl<'tree> TreeCursor<'tree> {
    #[inline]
    pub fn node(&self) -> Node<'tree> {
        Node {
            tree: self.tree,
            index: self.at,
        }
    }

    /// The current node's field, or `None` at the node the cursor started from.
    #[inline]
    pub fn field_name(&self) -> Option<&'static str> {
        if self.at == self.root {
            return None;
        }
        self.node().field_name()
    }

    #[inline]
    pub fn reset(&mut self, node: Node<'tree>) {
        *self = node.walk();
    }

    #[inline]
    pub fn goto_first_child(&mut self) -> bool {
        let inside = self.node().record().subtree_end > self.at + 1;
        self.at += u32::from(inside);
        inside
    }

    #[inline]
    pub fn goto_next_sibling(&mut self) -> bool {
        if self.at == self.root {
            return false;
        }
        match self.node().following() {
            Some(sibling) => {
                self.at = sibling.index;
                true
            }
            None => false,
        }
    }

    #[inline]
    pub fn goto_parent(&mut self) -> bool {
        if self.at == self.root {
            return false;
        }
        self.at = self.node().record().parent;
        true
    }
}

#[cfg(test)]
mod tests;
