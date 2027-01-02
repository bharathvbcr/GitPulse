// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! JSON as a flat list of values that folds, read without recursion and kept
//! up to the first mistake. Ported from `src/lib/files/preview/jsonTree.ts`;
//! offsets are bytes.

use std::collections::{HashMap, HashSet};

use waylode_gpui_views::kit::format::plural;

pub const MAX_NODES: usize = 200_000;
pub const MAX_DEPTH: usize = 500;
pub const MAX_PROBLEMS: usize = 50;
pub const MAX_BAD_LINES: usize = 1_000;
const EXPAND_ALL_BELOW: usize = 300;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JsonKind {
    Object,
    Array,
    String,
    Number,
    Boolean,
    Null,
    /// The root of a file with one value on each line.
    Lines,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Key {
    Name(String),
    Index(usize),
}

#[derive(Clone, Debug)]
pub struct JsonNode {
    pub kind: JsonKind,
    pub key: Option<Key>,
    pub parent: Option<usize>,
    pub depth: usize,
    pub start: usize,
    pub end: usize,
    pub children: usize,
    /// The node after everything in this one.
    pub next: usize,
}

impl JsonNode {
    pub fn can_open(&self) -> bool {
        self.children > 0
            && matches!(
                self.kind,
                JsonKind::Object | JsonKind::Array | JsonKind::Lines
            )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JsonProblem {
    pub message: String,
    pub line: usize,
    pub column: usize,
}

#[derive(Clone, Debug, Default)]
pub struct JsonDocument {
    pub text: String,
    pub nodes: Vec<JsonNode>,
    /// The first [`MAX_PROBLEMS`] of `problem_count`.
    pub problems: Vec<JsonProblem>,
    pub problem_count: usize,
    pub truncated: bool,
    pub too_many_bad_lines: bool,
    /// It has comments or trailing commas, which strict JSON does not.
    pub relaxed: bool,
}

enum Stop {
    Full,
    Bad(String, usize),
}

fn bad<T>(message: impl Into<String>, at: usize) -> Result<T, Stop> {
    Err(Stop::Bad(message.into(), at))
}

/// Line and column, both from 1, the column in characters.
pub fn position_of(text: &str, offset: usize) -> (usize, usize) {
    let mut at = offset.min(text.len());
    while !text.is_char_boundary(at) {
        at -= 1;
    }
    let before = &text[..at];
    let start = before.rfind('\n').map_or(0, |it| it + 1);
    let lines = before.bytes().filter(|&it| it == b'\n').count();
    (lines + 1, before[start..].chars().count() + 1)
}

struct Reader<'a> {
    document: &'a mut JsonDocument,
    text: &'a str,
    at: usize,
    to: usize,
    open: Vec<usize>,
    root: Option<usize>,
    max_nodes: usize,
}

impl Reader<'_> {
    fn peek(&self) -> Option<u8> {
        (self.at < self.to).then(|| self.text.as_bytes()[self.at])
    }

    fn rest(&self) -> &str {
        &self.text[self.at..self.to]
    }

    fn space(&mut self) -> Result<(), Stop> {
        loop {
            let rest = self.rest();
            self.at += rest.len()
                - rest
                    .trim_start_matches([' ', '\t', '\r', '\n', '\u{feff}'])
                    .len();
            if self.peek() != Some(b'/') {
                return Ok(());
            }
            let rest = self.rest();
            if rest.starts_with("//") {
                self.at += rest.find('\n').unwrap_or(rest.len());
            } else if let Some(body) = rest.strip_prefix("/*") {
                match body.find("*/") {
                    Some(end) => self.at += end + 4,
                    None => return bad("This comment is never closed", self.at),
                }
            } else {
                return bad("Unexpected \"/\"", self.at);
            }
            self.document.relaxed = true;
        }
    }

    fn string(&mut self) -> Result<String, Stop> {
        let start = self.at;
        self.at += 1;
        loop {
            match self.peek() {
                Some(b'"') => break,
                Some(b'\\') => self.at += 2,
                None | Some(b'\n') => {
                    self.at = self.at.min(self.to);
                    return bad("This string is never closed", start);
                }
                Some(_) => self.at += 1,
            }
        }
        self.at += 1;
        let raw = self.text.get(start..self.at);
        match raw.and_then(|it| serde_json::from_str(it).ok()) {
            Some(text) => Ok(text),
            None => bad(
                "This string has an invalid escape or control character",
                start,
            ),
        }
    }

    fn value(&mut self, key: Option<Key>) -> Result<(), Stop> {
        if self.document.nodes.len() >= self.max_nodes {
            return Err(Stop::Full);
        }
        let start = self.at;
        let Some(first) = self.peek() else {
            return bad("A value is missing at the end", self.to);
        };
        let word = |it: &str| {
            let end = it
                .find(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_' || ch == '$'))
                .unwrap_or(it.len());
            it[..end].to_string()
        };
        let kind = match first {
            b'{' | b'[' => {
                if self.open.len() >= MAX_DEPTH {
                    return bad(format!("Nested more than {MAX_DEPTH} levels deep"), start);
                }
                self.at += 1;
                if first == b'{' {
                    JsonKind::Object
                } else {
                    JsonKind::Array
                }
            }
            b'"' => {
                self.string()?;
                JsonKind::String
            }
            b'-' | b'0'..=b'9' => {
                let len = number_length(self.rest().as_bytes());
                if len == 0 {
                    return bad("Expected a value, found \"-\"", start);
                }
                self.at += len;
                let after = self.rest().chars().next();
                if after.is_some_and(|it| it.is_ascii_alphanumeric() || it == '_' || it == '.') {
                    return bad("This is not a valid number", start);
                }
                JsonKind::Number
            }
            _ => {
                let word = word(self.rest());
                self.at += word.len();
                match word.as_str() {
                    "true" | "false" => JsonKind::Boolean,
                    "null" => JsonKind::Null,
                    _ => {
                        let found: String = if word.is_empty() || first.is_ascii_digit() {
                            self.text[start..].chars().take(1).collect()
                        } else {
                            word.chars().take(40).collect()
                        };
                        return bad(format!("Expected a value, found \"{found}\""), start);
                    }
                }
            }
        };
        let parent = self.open.last().copied().or(self.root);
        let base = self.root.map_or(0, |it| self.document.nodes[it].depth + 1);
        let index = self.document.nodes.len();
        self.document.nodes.push(JsonNode {
            kind,
            key,
            parent,
            depth: base + self.open.len(),
            start,
            end: self.at,
            children: 0,
            next: index + 1,
        });
        if let Some(parent) = parent {
            self.document.nodes[parent].children += 1;
        }
        if matches!(kind, JsonKind::Object | JsonKind::Array) {
            self.open.push(index);
        }
        Ok(())
    }

    fn close(&mut self) {
        if let Some(index) = self.open.pop() {
            let next = self.document.nodes.len();
            let node = &mut self.document.nodes[index];
            node.end = self.at.min(self.to);
            node.next = next;
        }
    }

    fn read(&mut self, key: Option<Key>) -> Result<(), Stop> {
        self.space()?;
        self.value(key)?;
        while let Some(&index) = self.open.last() {
            let node = &self.document.nodes[index];
            let (children, start) = (node.children, node.start);
            let is_object = node.kind == JsonKind::Object;
            let end = if is_object { b'}' } else { b']' };
            let never = if is_object {
                "This object is never closed"
            } else {
                "This array is never closed"
            };
            self.space()?;
            if children > 0 && self.peek() == Some(b',') {
                self.at += 1;
                self.space()?;
                self.document.relaxed |= self.peek() == Some(end);
            } else if children > 0 && self.peek().is_some_and(|it| it != end) {
                return bad(format!("Expected \",\" or \"{}\"", end as char), self.at);
            }
            match self.peek() {
                None => return bad(never, start),
                Some(it) if it == end => {
                    self.at += 1;
                    self.close();
                }
                Some(_) if !is_object => self.value(Some(Key::Index(children)))?,
                Some(b'"') => {
                    let name = self.string()?;
                    self.space()?;
                    if self.peek() != Some(b':') {
                        return bad("Expected \":\" after the property name", self.at);
                    }
                    self.at += 1;
                    self.space()?;
                    self.value(Some(Key::Name(name)))?;
                }
                Some(_) => return bad("Expected a property name in double quotes", self.at),
            }
        }
        self.space()?;
        if self.at < self.to {
            return bad("Unexpected text after the end of the value", self.at);
        }
        Ok(())
    }
}

/// How much of the start is a JSON number.
fn number_length(text: &[u8]) -> usize {
    let digits = |from: usize| {
        text[from.min(text.len())..]
            .iter()
            .take_while(|it| it.is_ascii_digit())
            .count()
    };
    let mut at = usize::from(text.first() == Some(&b'-'));
    match digits(at) {
        0 => return 0,
        _ if text[at] == b'0' => at += 1,
        n => at += n,
    }
    if text.get(at) == Some(&b'.') && digits(at + 1) > 0 {
        at += 1 + digits(at + 1);
    }
    if matches!(text.get(at), Some(b'e' | b'E')) {
        let sign = usize::from(matches!(text.get(at + 1), Some(b'+' | b'-')));
        if digits(at + 1 + sign) > 0 {
            at += 1 + sign + digits(at + 1 + sign);
        }
    }
    at
}

pub fn parse(text: &str, lines: bool) -> JsonDocument {
    parse_up_to(text, lines, MAX_NODES)
}

fn parse_up_to(text: &str, lines: bool, max_nodes: usize) -> JsonDocument {
    let mut document = JsonDocument {
        text: text.into(),
        ..Default::default()
    };
    // False when there is no more room.
    let read = |document: &mut JsonDocument, from: usize, to: usize, key, line: Option<usize>| {
        let mut reader = Reader {
            root: line.map(|_| 0),
            document,
            text,
            at: from,
            to,
            open: Vec::new(),
            max_nodes,
        };
        let result = reader.read(key);
        while !reader.open.is_empty() {
            reader.close();
        }
        match result {
            Ok(()) => true,
            Err(Stop::Full) => {
                document.truncated = true;
                false
            }
            Err(Stop::Bad(message, at)) => {
                document.problem_count += 1;
                if document.problems.len() < MAX_PROBLEMS {
                    let (line, column) = match line {
                        Some(line) => (line, text[from..at].chars().count() + 1),
                        None => position_of(text, at),
                    };
                    document.problems.push(JsonProblem {
                        message,
                        line,
                        column,
                    });
                }
                true
            }
        }
    };
    if !lines {
        read(&mut document, 0, text.len(), None, None);
        return document;
    }
    document.nodes.push(JsonNode {
        kind: JsonKind::Lines,
        key: None,
        parent: None,
        depth: 0,
        start: 0,
        end: text.len(),
        children: 0,
        next: 1,
    });
    let (mut start, mut record) = (0, 0);
    for (i, line) in text.split('\n').enumerate() {
        let end = start + line.len();
        if !line.trim().is_empty() {
            let key = Some(Key::Index(record));
            record += 1;
            if !read(&mut document, start, end, key, Some(i + 1)) {
                break;
            }
            if document.problem_count >= MAX_BAD_LINES && !text[end..].trim().is_empty() {
                document.truncated = true;
                document.too_many_bad_lines = true;
                break;
            }
        }
        start = end + 1;
    }
    document.nodes[0].next = document.nodes.len();
    document
}

impl JsonDocument {
    /// The values to draw, without what is in a closed one.
    pub fn visible(&self, closed: &HashSet<usize>) -> Vec<usize> {
        let mut rows = Vec::new();
        let mut i = 0;
        while let Some(node) = self.nodes.get(i) {
            rows.push(i);
            i = if closed.contains(&i) {
                node.next
            } else {
                i + 1
            };
        }
        rows
    }

    /// Everything that opens, but the root.
    pub fn all_closed(&self) -> HashSet<usize> {
        let nodes = self.nodes.iter().enumerate().skip(1);
        nodes
            .filter(|(_, it)| it.can_open())
            .map(|(i, _)| i)
            .collect()
    }

    /// A large document opens on its first two levels.
    pub fn first_closed(&self) -> HashSet<usize> {
        if self.nodes.len() <= EXPAND_ALL_BELOW {
            return HashSet::new();
        }
        let nodes = self.nodes.iter().enumerate();
        nodes
            .filter(|(_, it)| it.depth >= 2 && it.can_open())
            .map(|(i, _)| i)
            .collect()
    }

    fn open_children(&self, index: usize) -> HashMap<&Key, usize> {
        let mut out = HashMap::new();
        let mut i = index + 1;
        while i < self.nodes[index].next {
            let node = &self.nodes[i];
            if let Some(key) = node.key.as_ref().filter(|_| node.can_open()) {
                out.insert(key, i);
            }
            i = node.next;
        }
        out
    }

    /// Keeps what was closed in an older reading of the same file, by key.
    pub fn carry_closed(&self, before: &JsonDocument, closed: &HashSet<usize>) -> HashSet<usize> {
        if before.nodes.is_empty() || self.nodes.is_empty() {
            return self.first_closed();
        }
        let mut carried = HashSet::new();
        let mut pairs = vec![(0, 0)];
        while let Some((old, now)) = pairs.pop() {
            if closed.contains(&old) && self.nodes[now].can_open() {
                carried.insert(now);
            }
            let olds = before.open_children(old);
            for (key, index) in self.open_children(now) {
                if let Some(&old) = olds.get(key) {
                    pairs.push((old, index));
                }
            }
        }
        carried
    }

    /// Where a value is, as JavaScript would reach it.
    pub fn path(&self, index: usize) -> String {
        let mut parts = Vec::new();
        let mut at = index;
        while at > 0 {
            let node = &self.nodes[at];
            parts.push(match &node.key {
                Some(Key::Index(i)) => format!("[{i}]"),
                Some(Key::Name(name)) if is_plain_name(name) => format!(".{name}"),
                Some(Key::Name(name)) => {
                    format!("[{}]", serde_json::to_string(name).unwrap_or_default())
                }
                None => String::new(),
            });
            match node.parent {
                Some(parent) => at = parent,
                None => break,
            }
        }
        parts.push("$".into());
        parts.reverse();
        parts.concat()
    }

    /// The value as written, a string without its quotes and escapes.
    pub fn value(&self, index: usize) -> String {
        let node = &self.nodes[index];
        let raw = &self.text[node.start..node.end];
        if node.kind == JsonKind::String {
            serde_json::from_str(raw).unwrap_or_else(|_| raw.to_string())
        } else {
            raw.to_string()
        }
    }

    /// What a row says of its value, and how much of it is not shown.
    pub fn summary(&self, index: usize, max_chars: usize) -> String {
        let node = &self.nodes[index];
        match (node.kind, node.children) {
            (JsonKind::Object, 0) => "{}".into(),
            (JsonKind::Array, 0) => "[]".into(),
            (JsonKind::Object, n) => format!("{{ {} }}", plural(n, "property", "properties")),
            (JsonKind::Array, n) => format!("[ {} ]", plural(n, "item", "items")),
            (JsonKind::Lines, n) => plural(n, "record", "records"),
            _ => {
                let raw = &self.text[node.start..node.end];
                match raw.char_indices().nth(max_chars) {
                    None => raw.into(),
                    Some((cut, _)) => {
                        let all = super::grouped(raw.chars().count());
                        format!("{}… ({all} characters)", &raw[..cut])
                    }
                }
            }
        }
    }
}

fn is_plain_name(name: &str) -> bool {
    let word = |it: char| it.is_ascii_alphanumeric() || it == '_' || it == '$';
    !name.starts_with(|it: char| it.is_ascii_digit()) && !name.is_empty() && name.chars().all(word)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    fn rebuild(document: &JsonDocument, index: usize) -> Value {
        let node = &document.nodes[index];
        let mut children = Vec::new();
        let mut i = index + 1;
        while i < node.next {
            children.push(i);
            i = document.nodes[i].next;
        }
        match node.kind {
            JsonKind::Array => children.iter().map(|&i| rebuild(document, i)).collect(),
            JsonKind::Object => Value::Object(
                children
                    .iter()
                    .map(|&i| match &document.nodes[i].key {
                        Some(Key::Name(name)) => (name.clone(), rebuild(document, i)),
                        other => panic!("{other:?}"),
                    })
                    .collect(),
            ),
            _ => serde_json::from_str(&document.text[node.start..node.end]).unwrap(),
        }
    }

    #[test]
    fn agrees_with_a_strict_reader() {
        for text in [
            r#"{"a":[1,-2.5e3,{"b":null}],"c":{},"d":[],"e":"x\n\u00e9\"","f":true}"#,
            " [ 1 , [ [ ] ] , false ] \n",
            "\"text\"",
            "0",
        ] {
            let document = parse(text, false);
            assert!(document.problems.is_empty() && !document.relaxed, "{text}");
            assert_eq!(
                rebuild(&document, 0),
                serde_json::from_str::<Value>(text).unwrap()
            );
        }
        for text in [
            "",
            "{",
            "[1 2]",
            "[,]",
            "{a:1}",
            "{\"a\" 1}",
            "01",
            "1.",
            "-",
            "tru",
            "[1]]",
            "\"a\nb\"",
            "\"\\x\"",
            "{'a':1}",
            "[1,,2]",
            "é",
        ] {
            assert_eq!(parse(text, false).problem_count, 1, "{text}");
        }
    }

    #[test]
    fn says_where_a_mistake_is_and_keeps_what_came_before() {
        let document = parse("{\n  \"a\": 1,\n  \"b\": oops\n}", false);
        let problem = JsonProblem {
            message: "Expected a value, found \"oops\"".into(),
            line: 3,
            column: 8,
        };
        assert_eq!(document.problems, [problem]);
        assert_eq!(rebuild(&document, 0), json!({"a": 1}));
        assert_eq!(document.nodes[0].next, 2);
        let open = &parse("{\n \"a\": [1,\n 2", false).problems[0];
        assert_eq!((open.line, open.column), (2, 7));
    }

    #[test]
    fn accepts_comments_and_trailing_commas_and_says_so() {
        for text in [
            "{ // note\n \"a\": [1, /* two */ 2,],\n}",
            "{\n  /* one\n     two */\n  \"a\": [1, /*\n*/ 2]\n}\n/* after\n */\n",
        ] {
            let document = parse(text, false);
            assert!(document.problems.is_empty() && document.relaxed);
            assert_eq!(rebuild(&document, 0), json!({"a": [1, 2]}));
        }
        assert_eq!(parse("1 /* open", false).problem_count, 1);
        assert!(!parse("{\"a\":\"// not a comment\"}", false).relaxed);
    }

    #[test]
    fn stays_inside_its_limits() {
        let long = "12345678901234567890";
        assert_eq!(parse(long, false).value(0), long);
        let document = parse(&"[".repeat(200_000), false);
        assert!(document.problems[0].message.contains("500"));
        assert_eq!(document.nodes.len(), MAX_DEPTH);
        let document = parse_up_to("[1,2,3,4]", false, 3);
        assert!(document.truncated && document.problem_count == 0);
        assert_eq!(rebuild(&document, 0), json!([1, 2]));
        assert!(!parse_up_to("[1,2]", false, 3).truncated);
    }

    #[test]
    fn reads_each_line_on_its_own() {
        let document = parse("{\"a\":1}\r\n\nbad\n{\"a\":[2]}\n", true);
        assert_eq!(
            (document.nodes[0].kind, document.nodes[0].children),
            (JsonKind::Lines, 2)
        );
        let problem = &document.problems[0];
        assert_eq!(
            (problem.line, problem.column, problem.message.as_str()),
            (3, 1, "Expected a value, found \"bad\"")
        );
        assert_eq!(document.path(document.nodes.len() - 1), "$[2].a[0]");
        assert_eq!(parse("[1,\n2]", true).problem_count, 2);
        let many = parse(&"x\n".repeat(80), true);
        assert_eq!(
            (many.problems.len(), many.problem_count),
            (MAX_PROBLEMS, 80)
        );
        let bad = parse(&"/*\n".repeat(MAX_BAD_LINES + 50), true);
        assert!(bad.truncated && bad.too_many_bad_lines);
        assert_eq!(bad.problem_count, MAX_BAD_LINES);
        let all = parse(&"/*\n".repeat(MAX_BAD_LINES), true);
        assert!(!all.truncated && !all.too_many_bad_lines);
    }

    #[test]
    fn folds_names_and_sums_up() {
        let document = parse(r#"{"a":{"x y":[10,"hi"]},"b":2}"#, false);
        assert_eq!(document.visible(&HashSet::new()), [0, 1, 2, 3, 4, 5]);
        assert_eq!(document.visible(&HashSet::from([1])), [0, 1, 5]);
        assert_eq!(document.all_closed(), HashSet::from([1, 2]));
        assert_eq!(document.path(0), "$");
        assert_eq!(document.path(4), "$.a[\"x y\"][1]");
        assert_eq!(
            (document.value(4), document.value(2)),
            ("hi".into(), "[10,\"hi\"]".into())
        );
        assert_eq!(document.summary(0, 300), "{ 2 properties }");
        assert_eq!(document.summary(1, 300), "{ 1 property }");
        let long = parse(&json!("x".repeat(500)).to_string(), false);
        assert!(long.summary(0, 300).ends_with("(502 characters)"));
        assert!(document.first_closed().is_empty());
        let rows: Vec<Value> = (0..200).map(|i| json!({ "i": i })).collect();
        assert_eq!(
            parse(&json!({ "rows": rows }).to_string(), false)
                .first_closed()
                .len(),
            200
        );

        let after = parse(r#"{"new":[0],"a":{"x y":[10,"hi"]}}"#, false);
        let carried = after.carry_closed(&document, &HashSet::from([2]));
        let paths: Vec<_> = carried.iter().map(|&i| after.path(i)).collect();
        assert_eq!(paths, ["$.a[\"x y\"]"]);
    }

    #[test]
    fn positions_count_from_one_and_clamp() {
        assert_eq!(position_of("a\nbc", 3), (2, 2));
        assert_eq!(position_of("a\nbc", 99), (2, 3));
        assert_eq!(position_of("", 0), (1, 1));
        assert_eq!(position_of("é", 1), (1, 1));
    }
}
