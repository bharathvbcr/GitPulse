//! A minimal openCypher subset over the graph.
//!
//! Ported from `src/devcouncil/indexing/graph/cypher.py`. The supported shape is
//! exactly one pattern:
//!
//! ```text
//! MATCH (a)[-[r:REL|REL]->(b)] [WHERE …] RETURN a[, r][, b] [LIMIT n]
//! ```
//!
//! # Everything here refuses rather than widens
//!
//! Five separate places could turn "I did not understand your question" into
//! "here is an answer", and all five are closed:
//!
//! * **The pattern is read, not skipped over.** The parser used to take
//!   whatever lay between `MATCH ` and ` RETURN ` and look only for `-[`, so
//!   `MATCH (((( RETURN ))))` — read back from the release binary on a real
//!   store — answered `ok: true` with fifty rows and `total: 18404`. Now the
//!   pattern is `(a)` or `(a)-[r:…]->(b)` exactly. The variables are fixed
//!   because the `WHERE` grammar and the row keys name them; a node label is
//!   refused rather than ignored, because this engine filters on nothing a
//!   label names and `(a:Function)` answering with every kind is the same
//!   silent over-answer.
//! * **`RETURN` names what the pattern bound.** The projection was never read,
//!   so `RETURN ))))` and `RETURN c` both answered with the pattern's rows. The
//!   row is the same whatever is projected — this engine projects nothing — so
//!   an item it cannot honour is refused instead of quietly not honoured.
//! * **An unreadable `WHERE` term is a refusal.** Dropping the term it could not
//!   parse and running the rest returns *every* row under `ok: true` — a
//!   strictly wrong answer to the question asked. `OR` is the sharpest case: an
//!   engine that only conjoins cannot honour it, so accepting it would silently
//!   run a different query.
//! * **`LIMIT` is a request, not an instruction.** `LIMIT 999999999` is caller
//!   text; the ceiling is the server's. Both numbers are reported, so a capped
//!   answer cannot be mistaken for the whole one.
//! * **`total` counts every match, not the ones that fit.** The Python loop used
//!   to `break` at the cap, which made `count` equal the cap: a query over 5,000
//!   matches and one over exactly 50 were indistinguishable.
//!
//! # The relationship vocabulary is the emitter's
//!
//! Validated against [`crate::EDGE_KIND_LABELS`] rather than a list restated
//! here. The Python version restated it, and drifted: it accepted `EXTENDS` and
//! `DECORATES` while the graph emits `inherits` and never emits a decoration
//! edge at all. Both queries parsed, both were "supported", and both matched
//! nothing — reported as an empty result rather than as a name that cannot
//! match. `EXTENDS` is kept as an explicit alias for `inherits`, and the answer
//! says which kind it actually ran against.

use serde_json::{json, Map, Value};

/// Most rows one query may materialise, whatever `LIMIT` asked for.
///
/// Matches the store's own search ceiling so the two surfaces agree about what
/// a large answer is.
pub const MAX_ROW_LIMIT: usize = 500;

/// Relationship names a caller may write that are not the emitted label.
///
/// One entry, and it is a rename rather than a synonym: the resolver's
/// `EdgeKind::Extends` is emitted as `inherits`. Written down so a query
/// carried over from the Python subset keeps working *and* the answer can say
/// which kind it ran against, instead of matching nothing.
const RELATIONSHIP_ALIASES: &[(&str, &str)] = &[("extends", "inherits")];

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WhereClause {
    /// `contains(a.name, '…')`
    pub name_filter: Option<String>,
    /// `starts with(b.path, '…')`
    pub path_prefix: Option<String>,
    /// Terms nobody could read.
    ///
    /// The point of the type. A parser that returned only the filters it
    /// understood reported an unreadable clause as "no filters", and the query
    /// then matched every row with nothing in the payload saying the filter had
    /// not run.
    pub unparsed: Vec<String>,
}

/// Split a `WHERE` clause into recognised filters and unrecognised terms.
///
/// Terms are conjunctions: `A AND B`. Anything else — an `OR`, a `NOT`, an
/// infix comparison, a field this subset does not index — lands in `unparsed`
/// rather than being dropped.
pub fn parse_where(clause: &str) -> WhereClause {
    let mut parsed = WhereClause::default();
    if clause.trim().is_empty() {
        return parsed;
    }
    // An engine that only conjoins cannot honour a disjunction, and accepting
    // one would run a strictly narrower query than the caller asked for. Caught
    // before the AND split, because `a OR b AND c` would otherwise be split into
    // terms that each look fine on their own.
    if split_on_keyword(clause, "OR").len() > 1 {
        parsed.unparsed.push(clause.trim().to_string());
        return parsed;
    }
    for term in split_on_keyword(clause, "AND") {
        let text = term.trim();
        if let Some(value) = call_argument(text, "contains", "a.name") {
            if parsed.name_filter.is_some() {
                parsed.unparsed.push(text.to_string());
            } else {
                parsed.name_filter = Some(value);
            }
        } else if let Some(value) = call_argument(text, "starts with", "b.path") {
            if parsed.path_prefix.is_some() {
                parsed.unparsed.push(text.to_string());
            } else {
                parsed.path_prefix = Some(value);
            }
        } else {
            parsed.unparsed.push(text.to_string());
        }
    }
    parsed
}

/// Split on a bare keyword, case-insensitively, respecting quotes.
///
/// A naive split would cut `contains(a.name, 'AND')` in half and then fail to
/// parse both halves — reporting a perfectly good filter as unreadable.
fn split_on_keyword<'a>(text: &'a str, keyword: &str) -> Vec<&'a str> {
    // ASCII folding only: offsets found in the folded copy slice `text`, and
    // Unicode case mapping changes byte lengths (`ﬁ` → `FI`, `ŉ` → `ʼN`). With
    // `to_uppercase()` every offset past such a character in a filter value
    // was off by one — `'ŉx') AND …` split as `'ŉx') A` — and a value that
    // grew enough would slice inside a character and panic. The keywords are
    // ASCII, so ASCII folding finds exactly the same ones.
    let upper = text.to_ascii_uppercase();
    let keyword = keyword.to_ascii_uppercase();
    let bytes = upper.as_bytes();
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut index = 0usize;
    let mut quote: Option<u8> = None;

    while index < bytes.len() {
        let byte = bytes[index];
        match quote {
            Some(open) => {
                if byte == open {
                    quote = None;
                }
                index += 1;
                continue;
            }
            None if byte == b'\'' || byte == b'"' => {
                quote = Some(byte);
                index += 1;
                continue;
            }
            None => {}
        }
        let ends_word = |at: usize| -> bool {
            at == 0 || at >= bytes.len() || !bytes[at].is_ascii_alphanumeric() && bytes[at] != b'_'
        };
        if bytes[index..].starts_with(keyword.as_bytes())
            && ends_word(index.wrapping_sub(1).min(bytes.len()))
            && (index == 0 || !bytes[index - 1].is_ascii_alphanumeric())
            && ends_word(index + keyword.len())
        {
            parts.push(&text[start..index]);
            index += keyword.len();
            start = index;
            continue;
        }
        index += 1;
    }
    parts.push(&text[start..]);
    parts
}

/// Match `name(field, 'value')` exactly, returning the quoted value.
///
/// Anchored on the *whole* term, and strictly: the closing parenthesis must be
/// the one that matches the opening parenthesis, and the quoted value must run
/// to just before it.
///
/// The loose version of this check — "starts with `contains(` and ends with
/// `)`" — accepted `contains(a.name, 'x') OR contains(a.name, 'y')` as a single
/// `contains` filter on `x`, silently running half the query that was asked and
/// reporting `ok: true`. That is the exact failure this module exists to
/// prevent, and it got in through the parser.
fn call_argument(term: &str, name: &str, field: &str) -> Option<String> {
    let term = term.trim();
    // The head is matched case-insensitively and with flexible spacing, because
    // `starts with (b.path, …)` is written every way a person writes it.
    let squashed = normalize_whitespace(term);
    // ASCII folding, for the same reason as `split_on_keyword`: `head.len()`
    // is used as an offset into `squashed`.
    let lower = squashed.to_ascii_lowercase();
    let head = format!("{name}(");
    let head_alt = format!("{name} (");
    let open_at = if lower.starts_with(&head) {
        head.len()
    } else if lower.starts_with(&head_alt) {
        head_alt.len()
    } else {
        return None;
    };

    // The matching close paren, respecting quotes. It must be the last
    // character of the term: anything after it is a second expression this
    // engine cannot evaluate.
    let bytes = squashed.as_bytes();
    let mut depth = 1usize;
    let mut quote: Option<u8> = None;
    let mut close_at = None;
    for (index, byte) in bytes.iter().enumerate().skip(open_at) {
        match quote {
            Some(open) if *byte == open => quote = None,
            Some(_) => {}
            None => match *byte {
                b'\'' | b'"' => quote = Some(*byte),
                b'(' => depth += 1,
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        close_at = Some(index);
                        break;
                    }
                }
                _ => {}
            },
        }
    }
    let close_at = close_at?;
    if close_at != bytes.len() - 1 {
        return None;
    }

    let inner = &squashed[open_at..close_at];
    let (lhs, rhs) = inner.split_once(',')?;
    if lhs.trim().to_lowercase() != field {
        return None;
    }
    let value = rhs.trim();
    let open = value.chars().next()?;
    if open != '\'' && open != '"' {
        return None;
    }
    // The closing quote must be the final character: `'x') or contains(a.name,
    // 'y'` also starts and ends with a quote, and accepting it is the bug above.
    if value.len() < 2 || !value.ends_with(open) {
        return None;
    }
    let unquoted = &value[open.len_utf8()..value.len() - open.len_utf8()];
    if unquoted.contains(open) {
        return None;
    }
    Some(unquoted.to_string())
}

/// The parsed form of a supported query.
#[derive(Debug, Clone)]
struct Pattern {
    relationships: Vec<String>,
    where_clause: WhereClause,
    limit_requested: usize,
}

/// Collapse syntax whitespace while preserving every character inside literals.
fn normalize_whitespace(text: &str) -> String {
    let mut normalized = String::with_capacity(text.len());
    let mut quote = None;
    let mut pending_space = false;
    for character in text.chars() {
        if let Some(open) = quote {
            normalized.push(character);
            if character == open {
                quote = None;
            }
        } else if character.is_whitespace() {
            pending_space = !normalized.is_empty();
        } else {
            if pending_space {
                normalized.push(' ');
                pending_space = false;
            }
            normalized.push(character);
            if character == '\'' || character == '"' {
                quote = Some(character);
            }
        }
    }
    normalized
}

/// Parse the one supported pattern, or say why it is not supported.
fn parse_query(query: &str, default_limit: usize) -> Result<Pattern, Value> {
    let normalized = normalize_whitespace(query);

    for clause in ["CREATE", "DELETE", "MERGE", "SET", "REMOVE", "DETACH"] {
        if split_on_keyword(&normalized, clause).len() > 1 {
            let msg = "Mutating Cypher clauses are not supported. This is a read-only index.";
            return Err(json!({
                "ok": false,
                "code": "mutating_clause",
                "error": msg,
                "recovery": crate::recovery::cypher_syntax_hint(format!(
                    "{msg} Use a read-only MATCH ... RETURN query, e.g.: {}",
                    crate::recovery::CYPHER_EXAMPLE_QUERY
                )),
            }));
        }
    }

    // Every clause boundary uses the same quote-aware, byte-safe scanner.
    // Looking for substrings parsed RETURN inside a literal as syntax and
    // accepted arbitrary input preceding the first MATCH.
    if !normalized.to_ascii_uppercase().starts_with("MATCH ") {
        return Err(syntax_error(
            &normalized,
            "missing_match",
            "Query must start with a MATCH clause. Expected: MATCH (a)-[r:calls|imports|…]->(b) WHERE … RETURN a, b LIMIT n",
        ));
    }
    let returns = split_on_keyword(&normalized["MATCH ".len()..], "RETURN");
    let [pattern_and_where, tail] = returns.as_slice() else {
        return Err(if returns.len() < 2 {
            syntax_error(
                &normalized,
                "missing_return",
                "Missing RETURN clause. Expected: MATCH (a)-[r:calls|imports|…]->(b) WHERE … RETURN a, b LIMIT n",
            )
        } else {
            syntax_error(
                &normalized,
                "duplicate_return",
                "Multiple RETURN clauses are not supported. Expected a single RETURN clause: MATCH … RETURN a, b LIMIT n",
            )
        });
    };
    if tail.trim().is_empty() {
        return Err(syntax_error(
            &normalized,
            "empty_return",
            "Empty RETURN clause: expected at least one bound variable or field (for example, RETURN a, b or RETURN a.name).",
        ));
    }
    let limits = split_on_keyword(tail, "LIMIT");
    let (projection, limit_requested) = match limits.as_slice() {
        [projection] => (*projection, default_limit),
        [projection, limit] => (
            *projection,
            limit.trim().parse::<usize>().map_err(|_| {
                syntax_error(
                    &normalized,
                    "invalid_limit",
                    format!(
                        "Invalid LIMIT clause value {:?}: expected a non-negative integer (for example, LIMIT 50).",
                        limit.trim()
                    ),
                )
            })?,
        ),
        _ => {
            return Err(syntax_error(
                &normalized,
                "duplicate_limit",
                "Multiple LIMIT clauses are not supported. Expected at most one LIMIT clause (for example, LIMIT 50).",
            ));
        }
    };
    if projection.trim().is_empty() {
        return Err(syntax_error(
            &normalized,
            "empty_return",
            "Empty RETURN clause before LIMIT: specify bound variables (e.g. RETURN a, b LIMIT 20).",
        ));
    }
    let wheres = split_on_keyword(pattern_and_where, "WHERE");
    let (pattern, where_text) = match wheres.as_slice() {
        [pattern] => (*pattern, ""),
        [pattern, clause] if !clause.trim().is_empty() => (*pattern, *clause),
        _ => {
            let message = if wheres.len() == 2 {
                "Empty WHERE clause. Expected a predicate such as WHERE contains(a.name, '…') or WHERE starts with(b.path, '…')."
            } else {
                "Multiple WHERE clauses are not supported. Combine predicates in one WHERE clause with AND (for example, WHERE contains(a.name, '…') AND starts with(b.path, '…'))."
            };
            return Err(syntax_error(&normalized, "invalid_where", message));
        }
    };

    let bound = parse_pattern(pattern).ok_or_else(|| {
        syntax_error(
            &normalized,
            "invalid_pattern",
            format!(
                "Unsupported MATCH pattern {:?}. Expected (a) or (a)-[r:calls|imports|…]->(b) using fixed variables a and b without node labels.",
                pattern.trim()
            ),
        )
    })?;
    if let Err(item) = validate_return(projection, &bound.variables) {
        return Err(unsupported_return(&normalized, &item, &bound.variables));
    }
    let mut where_clause = parse_where(where_text);
    if where_clause.path_prefix.is_some() && !bound.variables.contains(&"b") {
        where_clause.unparsed.push(where_text.trim().to_string());
    }
    let relationships = bound.relationships;

    let mut resolved = Vec::with_capacity(relationships.len());
    for name in &relationships {
        let canonical = RELATIONSHIP_ALIASES
            .iter()
            .find(|(alias, _)| alias == name)
            .map(|(_, canonical)| (*canonical).to_string())
            .unwrap_or_else(|| name.clone());
        if !crate::EDGE_KIND_LABELS.contains(&canonical.as_str()) {
            let error = format!(
                "Unknown relationship type '{name}'. This graph emits: {}. \
            Refusing rather than returning an empty result, which would read as 'nothing matches' \
            rather than 'that name cannot match'.",
                crate::EDGE_KIND_LABELS.join(", ")
            );
            return Err(json!({
                "ok": false,
                "code": "unknown_relationship",
                "error": error,
                "known_relationships": crate::EDGE_KIND_LABELS,
                "recovery": crate::recovery::cypher_syntax_hint(format!(
                    "Use one of the known relationship types ({}). Example: {}",
                    crate::EDGE_KIND_LABELS.join(", "),
                    crate::recovery::CYPHER_EXAMPLE_QUERY
                )),
            }));
        }
        resolved.push(canonical);
    }

    Ok(Pattern {
        relationships: resolved,
        where_clause,
        limit_requested,
    })
}

/// What a pattern binds: its variables, and the relationship names between them.
struct BoundPattern {
    variables: Vec<&'static str>,
    relationships: Vec<String>,
}

/// Read `(a)` or `(a)-[r:k1|k2]->(b)`, and nothing else.
///
/// The variables are fixed as `a` and `b` because the `WHERE` grammar names
/// them (`contains(a.name, …)`, `starts with(b.path, …)`) and the rows are
/// keyed `a_*`/`b_*`: a pattern binding `x` would run with filters that can
/// never apply. `r` is bound only when the relationship is written `r:…`.
/// A label is refused rather than ignored — see the module docs.
fn parse_pattern(pattern: &str) -> Option<BoundPattern> {
    let rest = pattern.trim().strip_prefix('(')?;
    let close = rest.find(')')?;
    if rest[..close].trim() != "a" {
        return None;
    }
    let rest = rest[close + 1..].trim();
    if rest.is_empty() {
        return Some(BoundPattern {
            variables: vec!["a"],
            relationships: Vec::new(),
        });
    }
    let rest = rest.strip_prefix("-[")?;
    let close = rest.find(']')?;
    let spec = rest[..close].trim();
    let rest = rest[close + 1..]
        .trim()
        .strip_prefix("->")?
        .trim()
        .strip_prefix('(')?;
    let close = rest.find(')')?;
    if rest[..close].trim() != "b" || !rest[close + 1..].trim().is_empty() {
        return None;
    }
    let (binds_r, names) = match spec.strip_prefix("r:") {
        Some(names) => (true, names),
        None => (false, spec.trim_prefix(':')),
    };
    let relationships: Vec<String> = names
        .split('|')
        .map(|name| name.trim().to_lowercase())
        .collect();
    if relationships.iter().any(String::is_empty) {
        return None;
    }
    let variables = if binds_r {
        vec!["a", "r", "b"]
    } else {
        vec!["a", "b"]
    };
    Some(BoundPattern {
        variables,
        relationships,
    })
}

/// The fields a row carries for a node variable, and so the only projections
/// this engine can honour.
const ROW_FIELDS: &[&str] = &["id", "name", "path", "kind"];

/// Every projected item names a variable the pattern bound, bare or with one
/// of [`ROW_FIELDS`]. Returns the first item it cannot honour.
fn validate_return(projection: &str, bound: &[&str]) -> Result<(), String> {
    let projection = projection.trim();
    if projection.is_empty() {
        return Err(String::new());
    }
    for item in projection.split(',') {
        let item = item.trim();
        let (variable, field) = match item.split_once('.') {
            Some((variable, field)) => (variable.trim(), Some(field.trim())),
            None => (item, None),
        };
        if !bound.contains(&variable) {
            return Err(item.to_string());
        }
        if let Some(field) = field {
            if variable == "r" || !ROW_FIELDS.contains(&field) {
                return Err(item.to_string());
            }
        }
    }
    Ok(())
}

fn unsupported_return(query: &str, item: &str, bound: &[&str]) -> Value {
    let fields = ROW_FIELDS
        .iter()
        .map(|field| format!("a.{field}"))
        .collect::<Vec<_>>()
        .join(", ");
    let error = format!(
        "Unsupported RETURN item {item:?}. This engine returns the bound variables' rows \
             whole: RETURN {}, or a field of a node ({fields}). Refusing rather than answering \
             with rows the caller did not ask for.",
        bound.join(", ")
    );
    json!({
        "ok": false,
        "code": "unsupported_return",
        "error": error,
        "query": query,
        "recovery": crate::recovery::cypher_syntax_hint(format!(
            "Project only bound variables ({}) or node fields ({fields}). Example: {}",
            bound.join(", "),
            crate::recovery::CYPHER_EXAMPLE_QUERY
        )),
    })
}

fn syntax_error(query: &str, code: &str, error: impl Into<String>) -> Value {
    let error = error.into();
    let recovery = crate::recovery::cypher_syntax_hint(format!(
        "{error} Valid example: {}",
        crate::recovery::CYPHER_EXAMPLE_QUERY
    ));
    json!({
        "ok": false,
        "code": code,
        "error": error,
        "query": query,
        "recovery": recovery,
    })
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or("")
}

/// Run a query against an already-built graph value.
pub fn run(graph: &Value, query: &str, default_limit: usize) -> Value {
    let pattern = match parse_query(query, default_limit) {
        Ok(pattern) => pattern,
        Err(error) => return error,
    };

    if !pattern.where_clause.unparsed.is_empty() {
        let error = format!(
            "Unsupported WHERE term(s): {}. Supported: contains(a.name, '…') and \
        starts with(b.path, '…'), joined by AND. Refusing rather than returning unfiltered rows.",
            pattern.where_clause.unparsed.join("; ")
        );
        return json!({
            "ok": false,
            "code": "unsupported_where",
            "error": error,
            "unparsed_where": pattern.where_clause.unparsed,
            "recovery": crate::recovery::cypher_syntax_hint(format!(
                "Use contains(a.name, '...') and/or starts with(b.path, '...') joined by AND. Example: {}",
                crate::recovery::CYPHER_EXAMPLE_QUERY
            )),
        });
    }

    let limit = pattern.limit_requested.clamp(1, MAX_ROW_LIMIT);
    let empty = Vec::new();
    let nodes = graph
        .get("nodes")
        .and_then(Value::as_array)
        .unwrap_or(&empty);
    let edges = graph
        .get("edges")
        .and_then(Value::as_array)
        .unwrap_or(&empty);
    let by_id: std::collections::BTreeMap<&str, &Value> =
        nodes.iter().map(|node| (text(node, "id"), node)).collect();

    let name_filter = pattern
        .where_clause
        .name_filter
        .as_deref()
        .map(str::to_lowercase);
    let path_prefix = pattern.where_clause.path_prefix.as_deref();

    let mut rows: Vec<Value> = Vec::new();
    // Counted over every match, never over the page. See the module docs.
    let mut total = 0usize;

    if pattern.relationships.is_empty() {
        for node in nodes {
            if let Some(needle) = &name_filter {
                if !text(node, "name").to_lowercase().contains(needle) {
                    continue;
                }
            }
            total += 1;
            if rows.len() < limit {
                rows.push(json!({
                    "a_id": text(node, "id"),
                    "a_name": text(node, "name"),
                    "a_path": text(node, "path"),
                    "a_kind": text(node, "kind"),
                }));
            }
        }
    } else {
        for edge in edges {
            if !pattern
                .relationships
                .iter()
                .any(|kind| kind == text(edge, "kind"))
            {
                continue;
            }
            let (Some(a), Some(b)) = (
                by_id.get(text(edge, "source")),
                by_id.get(text(edge, "target")),
            ) else {
                continue;
            };
            if let Some(needle) = &name_filter {
                if !text(a, "name").to_lowercase().contains(needle) {
                    continue;
                }
            }
            if let Some(prefix) = path_prefix {
                if !text(b, "path").starts_with(prefix) {
                    continue;
                }
            }
            total += 1;
            if rows.len() < limit {
                let mut row = json!({
                    "a_id": text(a, "id"), "a_name": text(a, "name"),
                    "a_path": text(a, "path"), "a_kind": text(a, "kind"),
                    "rel": text(edge, "kind"),
                    "b_id": text(b, "id"), "b_name": text(b, "name"),
                    "b_path": text(b, "path"), "b_kind": text(b, "kind"),
                });
                // What the edge rests on, when the graph value says. A graph
                // built by `code_graph::graph_core` always does; a hand-built
                // one that does not gets no key, never an invented value.
                for (row_key, edge_key) in [
                    ("confidence", "confidence"),
                    ("resolution_kind", "resolution"),
                    ("resolution_source", "resolution_source"),
                ] {
                    if let Some(value) = edge.get(edge_key).and_then(Value::as_str) {
                        row[row_key] = json!(value);
                    }
                }
                rows.push(row);
            }
        }
    }

    let mut result = Map::new();
    result.insert("ok".into(), json!(true));
    result.insert("shown".into(), json!(rows.len()));
    result.insert("total".into(), json!(total));
    result.insert("truncated".into(), json!(rows.len() < total));
    result.insert("limit_requested".into(), json!(pattern.limit_requested));
    result.insert("limit_applied".into(), json!(limit));
    result.insert(
        "limit_capped".into(),
        json!(limit != pattern.limit_requested),
    );
    // The kinds actually queried, after alias resolution — so a caller who wrote
    // `EXTENDS` can see the answer came from `inherits`.
    result.insert("relationships".into(), json!(pattern.relationships));
    result.insert("rows".into(), json!(rows));
    let mut value = Value::Object(result);
    attach_cypher_honesty(
        &mut value,
        crate::honesty::HonestyEnvelope::unverified(
            "in-memory graph value has no store handle to verify working-tree freshness",
        ),
    );
    value
}

struct CypherNode {
    id: String,
    name: String,
    path: String,
    kind: &'static str,
}

fn parse_validated_pattern(query: &str, default_limit: usize) -> Result<Pattern, Value> {
    let pattern = parse_query(query, default_limit)?;
    if !pattern.where_clause.unparsed.is_empty() {
        return Err(json!({
            "ok": false,
            "code": "unsupported_where",
            "error": format!(
                "Unsupported WHERE term(s): {}. Supported: contains(a.name, '…') and \
        starts with(b.path, '…'), joined by AND. Refusing rather than returning unfiltered rows.",
                pattern.where_clause.unparsed.join("; ")
            ),
            "unparsed_where": pattern.where_clause.unparsed,
            "recovery": crate::recovery::cypher_syntax_hint(format!(
                "Use contains(a.name, '...') and/or starts with(b.path, '...') joined by AND. Example: {}",
                crate::recovery::CYPHER_EXAMPLE_QUERY
            )),
        }));
    }
    Ok(pattern)
}

fn execute_cypher_over_nodes<F>(
    pattern: Pattern,
    nodes: Vec<CypherNode>,
    load_edges: F,
    cancel: &crate::cancel::Cancel,
) -> anyhow::Result<Value>
where
    F: FnOnce() -> anyhow::Result<Option<std::sync::Arc<devmap_store::GenerationEdges>>>,
{
    let limit = pattern.limit_requested.clamp(1, MAX_ROW_LIMIT);
    let name_filter = pattern
        .where_clause
        .name_filter
        .as_deref()
        .map(str::to_lowercase);
    let path_prefix = pattern.where_clause.path_prefix.as_deref();

    let mut rows: Vec<Value> = Vec::new();
    let mut total = 0usize;

    if pattern.relationships.is_empty() {
        for (idx, node) in nodes.iter().enumerate() {
            cancel.check_every(idx + 1)?;
            if let Some(needle) = &name_filter {
                if !node.name.to_lowercase().contains(needle) {
                    continue;
                }
            }
            total += 1;
            if rows.len() < limit {
                rows.push(json!({
                    "a_id": node.id,
                    "a_name": node.name,
                    "a_path": node.path,
                    "a_kind": node.kind,
                }));
            }
        }
    } else {
        let by_id: std::collections::HashMap<&str, &CypherNode> =
            nodes.iter().map(|node| (node.id.as_str(), node)).collect();
        let edge_index = load_edges()?;
        if let Some(edge_index) = edge_index {
            // Collect, sort, and deduplicate matching edges identically to
            // `code_graph::graph_core` so row order and multiplicity match 1:1.
            let mut edge_keys: Vec<(
                &str,
                &str,
                &'static str,
                &'static str,
                &'static str,
                &'static str,
            )> = Vec::new();
            for eid in 0..edge_index.len() as u32 {
                cancel.check_every(eid as usize + 1)?;
                let kind_label = crate::code_graph::edge_kind_label(edge_index.kind(eid));
                if !pattern.relationships.iter().any(|k| k == kind_label) {
                    continue;
                }
                let res = edge_index.resolution(eid);
                edge_keys.push((
                    edge_index.source_symbol(eid),
                    edge_index.target_symbol(eid),
                    kind_label,
                    crate::code_graph::confidence_label(edge_index.confidence(eid)),
                    res.kind.label(),
                    res.source.label(),
                ));
            }
            edge_keys.sort_unstable();
            edge_keys.dedup_by(|left, right| {
                (left.0, left.1, left.2, left.3) == (right.0, right.1, right.2, right.3)
            });

            for (idx, (source, target, kind, confidence, resolution_kind, resolution_source)) in
                edge_keys.into_iter().enumerate()
            {
                cancel.check_every(idx + 1)?;
                let (Some(a), Some(b)) = (by_id.get(source), by_id.get(target)) else {
                    continue;
                };
                if let Some(needle) = &name_filter {
                    if !a.name.to_lowercase().contains(needle) {
                        continue;
                    }
                }
                if let Some(prefix) = path_prefix {
                    if !b.path.starts_with(prefix) {
                        continue;
                    }
                }
                total += 1;
                if rows.len() < limit {
                    rows.push(json!({
                        "a_id": a.id, "a_name": a.name,
                        "a_path": a.path, "a_kind": a.kind,
                        "rel": kind,
                        "b_id": b.id, "b_name": b.name,
                        "b_path": b.path, "b_kind": b.kind,
                        "confidence": confidence,
                        "resolution_kind": resolution_kind,
                        "resolution_source": resolution_source,
                    }));
                }
            }
        }
    }

    cancel.check()?;
    Ok(format_cypher_result(&pattern, limit, rows, total))
}

fn relationship_label_to_persisted_edge_kind(label: &str) -> Option<&'static str> {
    match label {
        "imports" => Some("Imports"),
        "calls" => Some("Calls"),
        "contains" => Some("Contains"),
        "defines" => Some("Defines"),
        "instantiates" => Some("Instantiates"),
        "inherits" => Some("Extends"),
        "implements" => Some("Implements"),
        "subscribes" => Some("SubscribesTo"),
        "routes_to" => Some("HandlesRoute"),
        "registers" => Some("Registers"),
        "wired_to" => Some("WiredTo"),
        "member_of" => Some("MemberOf"),
        "depends_on" => Some("DependsOn"),
        "taint_flow" => Some("TaintFlow"),
        "references" => Some("References"),
        _ => None,
    }
}

fn persisted_edge_kind_to_label(stored: &str) -> &'static str {
    match stored {
        "Imports" => "imports",
        "Calls" => "calls",
        "Contains" => "contains",
        "Defines" => "defines",
        "Instantiates" => "instantiates",
        "Extends" => "inherits",
        "Implements" => "implements",
        "SubscribesTo" => "subscribes",
        "HandlesRoute" => "routes_to",
        "Registers" => "registers",
        "WiredTo" => "wired_to",
        "MemberOf" => "member_of",
        "DependsOn" => "depends_on",
        "TaintFlow" => "taint_flow",
        "References" => "references",
        _ => "references",
    }
}

fn format_cypher_result(pattern: &Pattern, limit: usize, rows: Vec<Value>, total: usize) -> Value {
    let mut result = Map::new();
    result.insert(
        "index_state".into(),
        json!(devmap_store::IndexState::Ready.as_str()),
    );
    result.insert("ok".into(), json!(true));
    result.insert("shown".into(), json!(rows.len()));
    result.insert("total".into(), json!(total));
    result.insert("truncated".into(), json!(rows.len() < total));
    result.insert("limit_requested".into(), json!(pattern.limit_requested));
    result.insert("limit_applied".into(), json!(limit));
    result.insert(
        "limit_capped".into(),
        json!(limit != pattern.limit_requested),
    );
    result.insert("relationships".into(), json!(pattern.relationships));
    result.insert("rows".into(), json!(rows));
    Value::Object(result)
}

/// Stamp `source_freshness`, `walk_incomplete`, and structured `honesty` onto a
/// Cypher result object, recording `limit_capped` when the server ceiling
/// clamped the caller's `LIMIT`.
fn attach_cypher_honesty(value: &mut Value, mut envelope: crate::honesty::HonestyEnvelope) {
    let Some(map) = value.as_object_mut() else {
        return;
    };
    if map.get("limit_capped").and_then(Value::as_bool) == Some(true) {
        let applied = map
            .get("limit_applied")
            .and_then(Value::as_u64)
            .and_then(|v| usize::try_from(v).ok())
            .unwrap_or(MAX_ROW_LIMIT);
        let requested = map
            .get("limit_requested")
            .and_then(Value::as_u64)
            .unwrap_or(applied as u64);
        envelope.push_caveat(crate::honesty::HonestyCaveat::WalkCap {
            category: crate::honesty::HonestyCategory::NodeLimit,
            count: Some(applied),
            message: format!(
                "Cypher LIMIT {requested} exceeded the server ceiling of {MAX_ROW_LIMIT} and \
                 was capped to {applied}; rows are a lower bound"
            ),
        });
    }
    envelope.apply_to_json(map);
}

fn store_cypher_envelope(
    store: &devmap_store::Store,
    has_relationships: bool,
) -> crate::honesty::HonestyEnvelope {
    let envelope = crate::honesty::HonestyEnvelope::from_store(store);
    if has_relationships {
        envelope.with_store_analysis_coverage(store)
    } else {
        envelope.with_store_analysis_status(store)
    }
}

/// Run a Cypher query directly against indexed SQLite tables (`payload_nodes`,
/// `payload_routes`, `edge_rows`, `file_rows`, `paths`) without decoding
/// `file_payloads`, reading source files from disk, or materializing a full
/// node/edge graph in Rust memory.
pub fn run_from_store(
    store: &devmap_store::Store,
    query: &str,
    default_limit: usize,
    cancel: &crate::cancel::Cancel,
) -> anyhow::Result<Value> {
    cancel.check()?;
    store
        .latest_generation_id()?
        .ok_or_else(|| anyhow::anyhow!("no committed generation: run `devmap build` first"))?;

    let pattern = match parse_validated_pattern(query, default_limit) {
        Ok(pattern) => pattern,
        Err(error) => return Ok(error),
    };
    let has_relationships = !pattern.relationships.is_empty();

    let can_pushdown_ascii = pattern
        .where_clause
        .name_filter
        .as_deref()
        .is_none_or(str::is_ascii);
    if can_pushdown_ascii {
        let limit = pattern.limit_requested.clamp(1, MAX_ROW_LIMIT);
        let name_filter = pattern
            .where_clause
            .name_filter
            .as_deref()
            .map(str::to_ascii_lowercase);
        if pattern.relationships.is_empty() {
            let (raw_rows, total) = store
                .cypher_query_nodes(name_filter.as_deref(), limit, &mut || {
                    cancel.check().is_err()
                })?
                .ok_or_else(|| anyhow::Error::new(crate::cancel::QueryCancelled))?;
            cancel.check()?;
            let rows = raw_rows
                .into_iter()
                .map(|row| {
                    json!({
                        "a_id": row.id,
                        "a_name": row.name,
                        "a_path": row.path,
                        "a_kind": crate::code_graph::node_kind_label_from_str(&row.kind),
                    })
                })
                .collect();
            let mut out = format_cypher_result(&pattern, limit, rows, total);
            attach_cypher_honesty(&mut out, store_cypher_envelope(store, false));
            return Ok(out);
        }

        let mut edge_kinds: Vec<&'static str> = Vec::with_capacity(pattern.relationships.len());
        for rel in &pattern.relationships {
            if let Some(kind) = relationship_label_to_persisted_edge_kind(rel) {
                if !edge_kinds.contains(&kind) {
                    edge_kinds.push(kind);
                }
            }
        }
        let (raw_rows, total) = store
            .cypher_query_edges(
                &edge_kinds,
                persisted_edge_kind_to_label,
                name_filter.as_deref(),
                pattern.where_clause.path_prefix.as_deref(),
                limit,
                &mut || cancel.check().is_err(),
            )?
            .ok_or_else(|| anyhow::Error::new(crate::cancel::QueryCancelled))?;
        cancel.check()?;
        let rows = raw_rows
            .into_iter()
            .map(|row| {
                json!({
                    "a_id": row.a.id,
                    "a_name": row.a.name,
                    "a_path": row.a.path,
                    "a_kind": crate::code_graph::node_kind_label_from_str(&row.a.kind),
                    "rel": persisted_edge_kind_to_label(&row.rel_edge_kind),
                    "b_id": row.b.id,
                    "b_name": row.b.name,
                    "b_path": row.b.path,
                    "b_kind": crate::code_graph::node_kind_label_from_str(&row.b.kind),
                    "confidence": row.confidence,
                    "resolution_kind": row.resolution_kind,
                    "resolution_source": row.resolution_source,
                })
            })
            .collect();
        let mut out = format_cypher_result(&pattern, limit, rows, total);
        attach_cypher_honesty(&mut out, store_cypher_envelope(store, true));
        return Ok(out);
    }

    let raw_nodes = store
        .latest_graph_nodes_until(&mut || cancel.check().is_err())?
        .ok_or_else(|| anyhow::Error::new(crate::cancel::QueryCancelled))?;
    let raw_routes = store
        .latest_routes_until(&mut || cancel.check().is_err())?
        .ok_or_else(|| anyhow::Error::new(crate::cancel::QueryCancelled))?;
    cancel.check()?;

    // Merge symbol nodes and route nodes per file in exact `code_graph.rs`
    // order (files sorted by path; within each file, symbols sorted by
    // (qualified_name, span_start, span_end) followed by routes in ord_in_file
    // order), keeping the first node for any duplicate id.
    let mut nodes: Vec<CypherNode> = Vec::with_capacity(raw_nodes.len() + raw_routes.len());
    let mut seen_ids: std::collections::HashSet<String> =
        std::collections::HashSet::with_capacity(raw_nodes.len() + raw_routes.len());
    let mut ni = 0usize;
    let mut ri = 0usize;
    let mut merged = 0usize;
    while ni < raw_nodes.len() || ri < raw_routes.len() {
        merged += 1;
        cancel.check_every(merged)?;
        let current_path: String = match (raw_nodes.get(ni), raw_routes.get(ri)) {
            (Some(n), Some(r)) => {
                if n.path <= r.path {
                    n.path.clone()
                } else {
                    r.path.clone()
                }
            }
            (Some(n), None) => n.path.clone(),
            (None, Some(r)) => r.path.clone(),
            (None, None) => break,
        };
        while let Some(n) = raw_nodes.get(ni) {
            if n.path != current_path {
                break;
            }
            ni += 1;
            if seen_ids.insert(n.id.clone()) {
                nodes.push(CypherNode {
                    id: n.id.clone(),
                    name: n.name.clone(),
                    path: n.path.clone(),
                    kind: crate::code_graph::node_kind_label_from_str(&n.kind),
                });
            }
        }
        while let Some(r) = raw_routes.get(ri) {
            if r.path != current_path {
                break;
            }
            ri += 1;
            if seen_ids.insert(r.node_id.clone()) {
                nodes.push(CypherNode {
                    id: r.node_id.clone(),
                    name: format!("{} {}", r.http_method, r.path_pattern),
                    path: r.path.clone(),
                    kind: crate::code_graph::node_kind_label(
                        devmap_extract::model::SymbolKind::Route,
                    ),
                });
            }
        }
    }
    drop(seen_ids);
    drop(raw_nodes);
    drop(raw_routes);

    let mut out =
        execute_cypher_over_nodes(pattern, nodes, || Ok(store.generation_edges()?), cancel)?;
    attach_cypher_honesty(&mut out, store_cypher_envelope(store, has_relationships));
    Ok(out)
}

/// Run a Cypher query against a stacked zero-copy worktree, merging the
/// immutable base store's nodes, routes, and edges with the worktree's
/// [`crate::overlay::WorktreeOverlay`] in exact `code_graph.rs` order.
///
/// Strictly read-only: never writes to the base SQLite store or delta store.
pub fn run_from_stacked(
    stacked: &crate::StackedStore,
    query: &str,
    default_limit: usize,
    cancel: &crate::cancel::Cancel,
) -> anyhow::Result<Value> {
    if !stacked.has_delta_changes() {
        let mut out = run_from_store(stacked.base_store(), query, default_limit, cancel)?;
        if let Some(map) = out.as_object_mut() {
            if let Ok(freshness) = serde_json::to_value(stacked.delta_source_freshness()) {
                map.insert("source_freshness".to_string(), freshness);
            }
        }
        return Ok(out);
    }

    cancel.check()?;
    let base = stacked.base_store();
    base.latest_generation_id()?
        .ok_or_else(|| anyhow::anyhow!("no committed generation: run `devmap build` first"))?;

    let pattern = match parse_validated_pattern(query, default_limit) {
        Ok(pattern) => pattern,
        Err(error) => return Ok(error),
    };
    let has_relationships = !pattern.relationships.is_empty();

    let raw_nodes = base
        .latest_graph_nodes_until(&mut || cancel.check().is_err())?
        .ok_or_else(|| anyhow::Error::new(crate::cancel::QueryCancelled))?;
    let raw_routes = base
        .latest_routes_until(&mut || cancel.check().is_err())?
        .ok_or_else(|| anyhow::Error::new(crate::cancel::QueryCancelled))?;
    cancel.check()?;

    let overlay = stacked.overlay();
    let is_shadowed_base_path = |path_str: &str| -> bool {
        let p = std::path::Path::new(path_str);
        overlay.is_file_tombstoned(p)
            || overlay.modified_files.contains_key(p)
            || overlay.added_extractions.contains_key(path_str)
    };

    // Collect non-tombstoned delta extractions sorted by file_path to match
    // `code_graph.rs` file ordering.
    let mut delta_extractions: Vec<&devmap_extract::model::Extraction> = overlay
        .added_extractions
        .iter()
        .filter(|(path, _)| !overlay.is_file_tombstoned(std::path::Path::new(path)))
        .map(|(_, ext)| ext)
        .collect();
    delta_extractions.sort_by(|left, right| left.file_path.cmp(&right.file_path));

    let delta_node_cap: usize = delta_extractions
        .iter()
        .map(|ext| ext.symbols.len() + ext.routes.len())
        .sum();
    let mut nodes: Vec<CypherNode> =
        Vec::with_capacity(raw_nodes.len() + raw_routes.len() + delta_node_cap);
    let mut seen_ids: std::collections::HashSet<String> = std::collections::HashSet::with_capacity(
        raw_nodes.len() + raw_routes.len() + delta_node_cap,
    );

    let mut ni = 0usize;
    let mut ri = 0usize;
    let mut di = 0usize;
    let mut merged = 0usize;

    loop {
        while let Some(n) = raw_nodes.get(ni) {
            if !is_shadowed_base_path(&n.path) {
                break;
            }
            ni += 1;
            merged += 1;
            cancel.check_every(merged)?;
        }
        while let Some(r) = raw_routes.get(ri) {
            if !is_shadowed_base_path(&r.path) {
                break;
            }
            ri += 1;
            merged += 1;
            cancel.check_every(merged)?;
        }

        let next_base_node_path = raw_nodes.get(ni).map(|n| n.path.as_str());
        let next_base_route_path = raw_routes.get(ri).map(|r| r.path.as_str());
        let next_delta_path = delta_extractions.get(di).map(|ext| ext.file_path.as_str());

        let Some(current_path) = [next_base_node_path, next_base_route_path, next_delta_path]
            .into_iter()
            .flatten()
            .min()
        else {
            break;
        };
        let current_path = current_path.to_string();

        merged += 1;
        cancel.check_every(merged)?;

        if delta_extractions
            .get(di)
            .is_some_and(|ext| ext.file_path == current_path)
        {
            while let Some(&ext) = delta_extractions.get(di) {
                if ext.file_path != current_path {
                    break;
                }
                di += 1;
                let mut symbols: Vec<&devmap_extract::model::ExtractedSymbol> =
                    ext.symbols.iter().collect();
                symbols.sort_by(|left, right| {
                    left.qualified_name
                        .cmp(&right.qualified_name)
                        .then_with(|| left.span.start_byte.cmp(&right.span.start_byte))
                        .then_with(|| left.span.end_byte.cmp(&right.span.end_byte))
                });
                for symbol in symbols {
                    merged += 1;
                    cancel.check_every(merged)?;
                    if seen_ids.insert(symbol.qualified_name.clone()) {
                        nodes.push(CypherNode {
                            id: symbol.qualified_name.clone(),
                            name: symbol.name.clone(),
                            path: ext.file_path.clone(),
                            kind: crate::code_graph::node_kind_label(symbol.kind),
                        });
                    }
                }
                for route in &ext.routes {
                    merged += 1;
                    cancel.check_every(merged)?;
                    let id = route.node_id(&ext.file_path);
                    if seen_ids.insert(id.clone()) {
                        nodes.push(CypherNode {
                            id,
                            name: format!("{} {}", route.http_method, route.path_pattern),
                            path: ext.file_path.clone(),
                            kind: crate::code_graph::node_kind_label(
                                devmap_extract::model::SymbolKind::Route,
                            ),
                        });
                    }
                }
            }
        } else {
            while let Some(n) = raw_nodes.get(ni) {
                if n.path != current_path {
                    break;
                }
                ni += 1;
                merged += 1;
                cancel.check_every(merged)?;
                if overlay.tombstoned_symbols.contains(&n.id) {
                    continue;
                }
                if seen_ids.insert(n.id.clone()) {
                    nodes.push(CypherNode {
                        id: n.id.clone(),
                        name: n.name.clone(),
                        path: n.path.clone(),
                        kind: crate::code_graph::node_kind_label_from_str(&n.kind),
                    });
                }
            }
            while let Some(r) = raw_routes.get(ri) {
                if r.path != current_path {
                    break;
                }
                ri += 1;
                merged += 1;
                cancel.check_every(merged)?;
                if seen_ids.insert(r.node_id.clone()) {
                    nodes.push(CypherNode {
                        id: r.node_id.clone(),
                        name: format!("{} {}", r.http_method, r.path_pattern),
                        path: r.path.clone(),
                        kind: crate::code_graph::node_kind_label(
                            devmap_extract::model::SymbolKind::Route,
                        ),
                    });
                }
            }
        }
    }
    drop(seen_ids);
    drop(raw_nodes);
    drop(raw_routes);

    let mut out = execute_cypher_over_nodes(
        pattern,
        nodes,
        || {
            Ok(stacked
                .generation_edges_with_id(cancel)?
                .map(|(_, idx)| idx))
        },
        cancel,
    )?;
    let envelope = crate::honesty::HonestyEnvelope::from_stacked(stacked);
    let envelope = if has_relationships {
        envelope.with_store_analysis_coverage(base)
    } else {
        envelope.with_store_analysis_status(base)
    };
    attach_cypher_honesty(&mut out, envelope);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn graph() -> Value {
        json!({
            "nodes": [
                {"id": "a.py", "name": "a.py", "kind": "file", "path": "a.py"},
                {"id": "b.py", "name": "b.py", "kind": "file", "path": "src/b.py"},
                {"id": "a.py::run", "name": "run", "kind": "function", "path": "a.py"},
                {"id": "b.py::helper", "name": "helper", "kind": "function", "path": "src/b.py"}
            ],
            "edges": [
                {"source": "a.py", "target": "b.py", "kind": "imports"},
                {"source": "a.py::run", "target": "b.py::helper", "kind": "calls"},
                {"source": "a.py::run", "target": "b.py::helper", "kind": "inherits"}
            ]
        })
    }

    #[test]
    fn a_mutating_clause_is_refused() {
        let result = run(&graph(), "MATCH (a) DELETE a RETURN a", 50);
        assert_eq!(result["ok"], json!(false));
        assert_eq!(result["code"], json!("mutating_clause"));
    }

    #[test]
    fn an_unreadable_where_term_refuses_rather_than_matching_everything() {
        // The defect this guards: dropping the term it could not parse returns
        // every row under `ok: true` — a strictly wrong answer to the question
        // that was asked.
        let result = run(
            &graph(),
            "MATCH (a)-[r:calls]->(b) WHERE a.kind = 'function' RETURN a, b",
            50,
        );
        assert_eq!(result["ok"], json!(false));
        assert_eq!(result["code"], json!("unsupported_where"));
        assert_eq!(result["unparsed_where"], json!(["a.kind = 'function'"]));
    }

    #[test]
    fn an_or_is_refused_because_this_engine_only_conjoins() {
        let result = run(
            &graph(),
            "MATCH (a)-[r:calls]->(b) WHERE contains(a.name, 'x') OR contains(a.name, 'y') \
RETURN a, b",
            50,
        );
        assert_eq!(result["ok"], json!(false), "{result}");
        assert_eq!(result["code"], json!("unsupported_where"));
    }

    #[test]
    fn a_relationship_the_graph_cannot_emit_is_named_not_answered_empty() {
        // The Python subset accepted `DECORATES`, the graph never emitted it,
        // and the query returned `ok: true` with zero rows — which reads as
        // "nothing matches" rather than "that name cannot match".
        let result = run(&graph(), "MATCH (a)-[r:DECORATES]->(b) RETURN a, b", 50);
        assert_eq!(result["ok"], json!(false));
        assert_eq!(result["code"], json!("unknown_relationship"));
        assert!(result["error"].as_str().unwrap().contains("inherits"));
    }

    #[test]
    fn extends_still_works_and_says_it_ran_as_inherits() {
        // The one rename: the resolver's `Extends` is emitted as `inherits`. A
        // query carried over from the Python subset keeps working, and the
        // answer says which kind it actually matched.
        let result = run(&graph(), "MATCH (a)-[r:EXTENDS]->(b) RETURN a, b", 50);
        assert_eq!(result["ok"], json!(true), "{result}");
        assert_eq!(result["relationships"], json!(["inherits"]));
        assert_eq!(result["total"], json!(1));
    }

    #[test]
    fn total_counts_every_match_not_the_page() {
        // The Python loop broke at the cap, so `count` equalled the cap: a
        // query over 5,000 matches and one over exactly 50 were
        // indistinguishable.
        let result = run(&graph(), "MATCH (a) RETURN a LIMIT 2", 50);
        assert_eq!(result["shown"], json!(2));
        assert_eq!(result["total"], json!(4));
        assert_eq!(result["truncated"], json!(true));
    }

    #[test]
    fn a_caller_supplied_limit_cannot_exceed_the_servers_ceiling() {
        let result = run(&graph(), "MATCH (a) RETURN a LIMIT 999999999", 50);
        assert_eq!(result["limit_requested"], json!(999999999u64));
        assert_eq!(result["limit_applied"], json!(MAX_ROW_LIMIT));
        assert_eq!(result["limit_capped"], json!(true));
    }

    #[test]
    fn the_two_supported_filters_actually_filter() {
        let named = run(
            &graph(),
            "MATCH (a)-[r:calls]->(b) WHERE contains(a.name, 'run') RETURN a, b",
            50,
        );
        assert_eq!(named["total"], json!(1), "{named}");

        let missed = run(
            &graph(),
            "MATCH (a)-[r:calls]->(b) WHERE contains(a.name, 'nope') RETURN a, b",
            50,
        );
        assert_eq!(missed["total"], json!(0));

        let prefixed = run(
            &graph(),
            "MATCH (a)-[r:imports]->(b) WHERE starts with(b.path, 'src/') RETURN a, b",
            50,
        );
        assert_eq!(prefixed["total"], json!(1), "{prefixed}");
    }

    #[test]
    fn both_filters_conjoin() {
        let result = run(
            &graph(),
            "MATCH (a)-[r:calls]->(b) WHERE contains(a.name, 'run') AND \
starts with(b.path, 'src/') RETURN a, b",
            50,
        );
        assert_eq!(result["total"], json!(1), "{result}");

        let contradictory = run(
            &graph(),
            "MATCH (a)-[r:calls]->(b) WHERE contains(a.name, 'run') AND \
starts with(b.path, 'nowhere/') RETURN a, b",
            50,
        );
        assert_eq!(contradictory["total"], json!(0));
    }

    #[test]
    fn a_quoted_and_does_not_split_the_term() {
        // A naive split cuts `contains(a.name, 'AND')` in half and then reports
        // a perfectly good filter as unreadable.
        let parsed = parse_where("contains(a.name, 'AND')");
        assert_eq!(parsed.name_filter.as_deref(), Some("AND"));
        assert!(parsed.unparsed.is_empty(), "{parsed:?}");
    }

    #[test]
    fn a_negated_term_is_not_read_as_the_positive_one() {
        // Matching a fragment inside `NOT contains(...)` would apply the
        // opposite filter and report success.
        let parsed = parse_where("NOT contains(a.name, 'run')");
        assert_eq!(parsed.name_filter, None);
        assert_eq!(parsed.unparsed.len(), 1);
    }

    #[test]
    fn the_filter_value_keeps_its_case() {
        let parsed = parse_where("contains(a.name, 'RunHandler')");
        assert_eq!(parsed.name_filter.as_deref(), Some("RunHandler"));
    }

    #[test]
    fn a_multi_relationship_query_matches_either() {
        let result = run(
            &graph(),
            "MATCH (a)-[r:calls|inherits]->(b) RETURN a, b",
            50,
        );
        assert_eq!(result["total"], json!(2), "{result}");
    }

    #[test]
    fn a_query_this_subset_cannot_read_is_refused_with_the_shape_it_wants() {
        let result = run(&graph(), "SHOW DATABASES", 50);
        assert_eq!(result["ok"], json!(false));
        assert_eq!(result["code"], json!("missing_match"));
        assert!(result["error"].as_str().unwrap().contains("MATCH"));
        assert!(result["recovery"]["suggestions"][0]
            .as_str()
            .unwrap()
            .contains("MATCH"));
    }

    /// The parser found `MATCH ` and ` RETURN ` and took whatever lay between
    /// as the pattern, so `MATCH (((( RETURN ))))` — read back from the
    /// release binary on a real store — answered `ok: true` with fifty rows
    /// and `total: 18404`: a query this engine could not read, reported as
    /// every node in the graph. The same hole let `(x)` bind a variable the
    /// WHERE grammar cannot name, and a label the engine never filters on.
    #[test]
    fn a_pattern_this_subset_cannot_read_is_refused_not_answered_as_every_node() {
        for (query, expected_code) in [
            ("MATCH (((( RETURN ))))", "invalid_pattern"),
            ("MATCH garbage RETURN a", "invalid_pattern"),
            ("MATCH (a RETURN a", "invalid_pattern"),
            ("MATCH (x) RETURN x", "invalid_pattern"),
            ("MATCH (a:Function) RETURN a", "invalid_pattern"),
            ("MATCH (a)-[r:calls]->(b RETURN a, b", "invalid_pattern"),
            (
                "MATCH (a)-[r:calls]->(b) extra RETURN a, b",
                "invalid_pattern",
            ),
            ("MATCH (a)-[r:calls]->(x) RETURN a", "invalid_pattern"),
            ("MATCH (a) RETURN", "empty_return"),
        ] {
            let result = run(&graph(), query, 50);
            assert_eq!(result["ok"], json!(false), "{query}: {result}");
            assert_eq!(result["code"], json!(expected_code), "{query}: {result}");
            assert!(
                result["recovery"]["suggestions"][0]
                    .as_str()
                    .unwrap_or("")
                    .contains("MATCH"),
                "{query}: {result}"
            );
        }
    }

    #[test]
    fn all_seven_invalid_cypher_forms_return_distinct_codes_and_recovery() {
        let cases = [
            ("SHOW DATABASES", "missing_match", "MATCH"),
            ("MATCH (a)", "missing_return", "RETURN"),
            ("MATCH (a) RETURN", "empty_return", "RETURN"),
            ("MATCH (a) RETURN a LIMIT abc", "invalid_limit", "LIMIT"),
            (
                "MATCH (a) RETURN a LIMIT 5 LIMIT 10",
                "duplicate_limit",
                "LIMIT",
            ),
            ("MATCH (a) WHERE RETURN a", "invalid_where", "WHERE"),
            ("MATCH (x) RETURN x", "invalid_pattern", "pattern"),
        ];
        let mut seen = std::collections::BTreeSet::new();
        for (query, expected_code, clause_hint) in cases {
            let result = run(&graph(), query, 50);
            assert_eq!(result["ok"], json!(false), "{query}: {result}");
            assert_eq!(result["code"], json!(expected_code), "{query}: {result}");
            assert!(seen.insert(expected_code), "duplicate code {expected_code}");
            let error = result["error"].as_str().unwrap_or("");
            assert!(
                error
                    .to_ascii_lowercase()
                    .contains(&clause_hint.to_ascii_lowercase()),
                "error for {query:?} should pinpoint {clause_hint}: {error}"
            );
            assert_eq!(
                result["recovery"]["kind"],
                json!("cypher_syntax_error"),
                "{query}: {result}"
            );
            assert_eq!(
                result["recovery"]["next_tool"],
                json!("devmap_cypher"),
                "{query}: {result}"
            );
            assert!(
                result["recovery"]["suggestions"][0]
                    .as_str()
                    .unwrap_or("")
                    .starts_with("MATCH "),
                "{query}: {result}"
            );
        }
    }

    /// Keyword positions were found in a `to_uppercase()` copy and used to
    /// slice the original. `ﬁ` uppercases to `FI` (three bytes to two) and
    /// `ŉ` to `ʼN` (two to three), so every offset past such a character was
    /// off by one: read back from the release binary, the filter value `'ﬁle'`
    /// was refused as `contains(a.name, 'ﬁle'` — its own closing paren cut off
    /// — and `'ŉx') AND …` came back as `'ŉx') A`. A value that grows enough
    /// lands the slice inside a character and panics. Case-folding for the
    /// keyword search has to preserve byte offsets, which only ASCII folding
    /// does.
    #[test]
    fn a_non_ascii_filter_value_does_not_shift_the_keywords() {
        for query in [
            "MATCH (a)-[r:calls]->(b) WHERE contains(a.name, 'ﬁle') AND \
             starts with(b.path, 'src/') RETURN a, b",
            "MATCH (a)-[r:calls]->(b) WHERE contains(a.name, 'ŉx') AND \
             starts with(b.path, 'src/') RETURN a, b LIMIT 3",
            "MATCH (a) WHERE contains(a.name, 'ŉŉŉŉ') RETURN a",
        ] {
            let result = run(&graph(), query, 50);
            assert_eq!(result["ok"], json!(true), "{query}: {result}");
        }
    }

    /// The RETURN clause was never read: `RETURN ))))` and `RETURN c` both
    /// answered with the pattern's rows. What comes back is always the bound
    /// variables' fields, so anything else in the projection is a request
    /// this engine silently did not honour.
    #[test]
    fn a_return_naming_nothing_the_pattern_bound_is_refused() {
        for query in [
            "MATCH (a) RETURN c",
            "MATCH (a) RETURN a, b",
            "MATCH (a) RETURN ))))",
            "MATCH (a)-[r:calls]->(b) RETURN a, b, z",
            "MATCH (a) RETURN a.colour",
        ] {
            let result = run(&graph(), query, 50);
            assert_eq!(result["ok"], json!(false), "{query}: {result}");
            assert_eq!(
                result["code"],
                json!("unsupported_return"),
                "{query}: {result}"
            );
        }
        // Every projection the documentation shows still runs.
        for query in [
            "MATCH (a) RETURN a",
            "MATCH (a) RETURN a.name, a.path LIMIT 2",
            "MATCH (a)-[r:calls]->(b) RETURN a, b",
            "MATCH (a)-[r:calls]->(b) RETURN a.id, b.id LIMIT 20",
            "MATCH (a)-[r:CALLS]->(b) RETURN a, r, b",
            "MATCH (a)-[:calls]->(b) RETURN a, b",
        ] {
            let result = run(&graph(), query, 50);
            assert_eq!(result["ok"], json!(true), "{query}: {result}");
        }
    }

    #[test]
    fn audit_unquoted_unicode_is_refused_without_panicking() {
        for value in ["é", "中", "🦀", "ﬁ", "ŉ", "OR", "AND"] {
            let parsed = parse_where(value);
            assert!(!parsed.unparsed.is_empty(), "{value:?}: {parsed:?}");
            let query = format!("MATCH (a) WHERE {value} RETURN a");
            let result = run(&graph(), &query, 50);
            assert_eq!(result["ok"], false, "{query}: {result}");
        }
    }

    #[test]
    fn audit_repeated_filters_cannot_silently_drop_a_conjunct() {
        let disjunction =
            "contains(a.name, 'x') OR contains(a.name, 'y') AND contains(a.name, 'z')";
        let parsed = parse_where(disjunction);
        assert_eq!(parsed.unparsed, vec![disjunction]);
        assert_eq!(parsed.name_filter, None);
        // A keyword prefix is one unsupported term, not a valid filter plus
        // an invented second fragment. The public parser reports that term.
        let prefix_term = "contains(a.name, 'run') ANDROID";
        let parsed = parse_where(prefix_term);
        assert_eq!(parsed.unparsed, vec![prefix_term]);
        assert_eq!(parsed.name_filter, None);
        for clause in [
            "contains(a.name, 'no-match') AND contains(a.name, 'run')",
            "starts with(b.path, 'no-match/') AND starts with(b.path, 'src/')",
            "AND contains(a.name, 'run')",
            "contains(a.name, 'run') AND",
            "contains(a.name, 'run') AND AND contains(a.name, 'run')",
        ] {
            let query = format!("MATCH (a)-[r:calls]->(b) WHERE {clause} RETURN a, b");
            let result = run(&graph(), &query, 50);
            assert_eq!(result["ok"], false, "{query}: {result}");
        }
    }

    #[test]
    fn audit_filter_literals_are_never_rewritten_or_parsed_as_clauses() {
        for literal in [
            "two  spaces",
            "tab\tinside",
            "line\ninside",
            "a RETURN b",
            "DELETE",
            "a WHERE b",
        ] {
            let graph = json!({"nodes": [{"id": "1", "name": literal}], "edges": []});
            let query = format!("MATCH (a) WHERE contains(a.name, '{literal}') RETURN a");
            let result = run(&graph, &query, 50);
            assert_eq!(result["ok"], true, "{query}: {result}");
            assert_eq!(result["total"], 1, "{query}: {result}");
            assert_eq!(
                parse_where(&format!("contains(a.name, '{literal}')"))
                    .name_filter
                    .as_deref(),
                Some(literal)
            );
        }
    }

    #[test]
    fn audit_only_complete_bound_patterns_can_be_answered() {
        for query in [
            "garbage MATCH (a) RETURN a",
            "MATCH (a) WHERE starts with(b.path, 'src/') RETURN a",
            "MATCH (a) WHERE RETURN a",
            "MATCH (a)-[r:calls||imports]->(b) RETURN a",
            "MATCH (a)-[r:|calls]->(b) RETURN a",
            "MATCH (a)-[r:calls|]->(b) RETURN a",
        ] {
            let result = run(&graph(), query, 50);
            assert_eq!(result["ok"], false, "{query}: {result}");
        }
    }

    #[test]
    fn audit_unicode_and_clause_stress_preserves_literals_and_never_panics() {
        let atoms = [
            "é", "中", "🦀", "ﬁ", "ŉ", "  ", "\t", "\n", "RETURN", "WHERE", "LIMIT", "DELETE",
            "AND", "OR", "_", "x",
        ];
        for first in atoms {
            for second in atoms {
                for third in atoms {
                    let literal = format!("{first}{second}{third}");
                    let graph = json!({"nodes": [{"id": "match", "name": literal}], "edges": []});
                    for quote in ['\'', '"'] {
                        let query = format!("\n MATCH\t(a) WHERE contains (a.name, {quote}{literal}{quote}) RETURN a LIMIT 1 ");
                        let result = run(&graph, &query, 50);
                        assert_eq!(result["ok"], true, "{query:?}: {result}");
                        assert_eq!(result["total"], 1, "{query:?}: {result}");
                    }
                    let malformed = format!("MATCH (a) WHERE {literal} RETURN a");
                    assert_eq!(run(&graph, &malformed, 50)["ok"], false, "{malformed:?}");
                }
            }
        }
        let syntax = "MATCH (a)-[r:calls]->(b) WHERE contains(a.name, 'run') RETURN a, b";
        for position in 0..=syntax.len() {
            for character in ['é', '中', '🦀', '\'', '"', '(', ')', '\0'] {
                let query = format!("{}{character}{}", &syntax[..position], &syntax[position..]);
                let result = run(&graph(), &query, usize::MAX);
                assert!(result["ok"].is_boolean(), "{query:?}: {result}");
                if result["ok"] == true {
                    assert!(result["shown"].as_u64().unwrap() <= MAX_ROW_LIMIT as u64);
                }
            }
        }
    }

    #[test]
    fn all_seven_parse_failure_sites_return_clause_specific_errors() {
        let cases = [
            // 1. Missing leading MATCH
            ("SHOW DATABASES", "start with a MATCH clause"),
            // 2a. Missing RETURN
            ("MATCH (a)", "Missing RETURN clause"),
            // 2b. Multiple RETURN
            ("MATCH (a) RETURN a RETURN a", "Multiple RETURN clauses"),
            // 3. Empty RETURN
            ("MATCH (a) RETURN", "Empty RETURN clause"),
            // 4. Invalid LIMIT value
            ("MATCH (a) RETURN a LIMIT abc", "Invalid LIMIT clause value"),
            // 5. Multiple LIMIT clauses
            (
                "MATCH (a) RETURN a LIMIT 5 LIMIT 10",
                "Multiple LIMIT clauses",
            ),
            // 6a. Empty WHERE clause
            ("MATCH (a) WHERE RETURN a", "Empty WHERE clause"),
            // 6b. Multiple WHERE clauses
            (
                "MATCH (a) WHERE contains(a.name, 'x') WHERE contains(a.name, 'y') RETURN a",
                "Multiple WHERE clauses",
            ),
            // 7. Unsupported MATCH pattern
            ("MATCH (a:Function) RETURN a", "Unsupported MATCH pattern"),
        ];
        for (query, expected_snippet) in cases {
            let result = run(&graph(), query, 50);
            assert_eq!(result["ok"], json!(false), "{query}: {result}");
            // Each failure site now carries its own code (see
            // all_seven_invalid_cypher_forms_return_distinct_codes_and_recovery)
            // and a structured recovery hint; the generic code is gone.
            assert_ne!(
                result["code"],
                json!("unsupported_query"),
                "{query}: {result}"
            );
            assert_eq!(
                result["recovery"]["kind"],
                json!("cypher_syntax_error"),
                "{query}: {result}"
            );
            let error = result["error"].as_str().expect("error string");
            assert!(
                error.contains(expected_snippet),
                "query {query:?} expected {expected_snippet:?} in error, got {error:?}"
            );
            assert!(
                !error.starts_with("Unsupported Cypher."),
                "query {query:?} still returned generic unsupported prose: {error:?}"
            );
        }
    }
}
