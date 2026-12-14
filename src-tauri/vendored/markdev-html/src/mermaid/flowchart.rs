//! Pure-Rust Mermaid Flowchart (`flowchart` / `graph`) IR parser and layered SVG layout.
//!
//! Supports variable-length arrows (`-->`, `--->`, `---->`, `===>`, `-.->`,
//! `--o`, `--x`, `o--o`, `x--x`, `~~~`), inline labeled arrows, nested
//! subgraphs with bottom-up container bounds, subgraph-targeted edges without
//! phantom nodes, and multiline `<tspan>` labels.

use std::collections::{HashMap, HashSet, VecDeque};

use super::frontend::preprocess;
use super::ir::{
    FlowArrowHead, FlowDirection, FlowEdge, FlowEdgeStyle, FlowEndpoint, FlowNode, FlowNodeShape,
    FlowSubgraph, FlowchartIr,
};
use super::svg::{clean_label, estimate_multiline_text_size, fmt_num, SvgBuilder};
use super::{MermaidError, MAX_EDGES, MAX_NODES};

pub fn parse(source: &str) -> Result<FlowchartIr, MermaidError> {
    let pre = preprocess(source)?;
    parse_lines(&pre.lines)
}

pub(crate) fn parse_lines(lines: &[String]) -> Result<FlowchartIr, MermaidError> {
    let mut iter = lines.iter().map(String::as_str);
    let header = iter
        .next()
        .ok_or_else(|| MermaidError::Parse("empty flowchart diagram".into()))?;
    let direction = parse_header(header)?;

    let mut nodes: Vec<FlowNode> = Vec::new();
    let mut node_index: HashMap<String, usize> = HashMap::new();
    let mut edges: Vec<FlowEdge> = Vec::new();
    let mut subgraphs: Vec<FlowSubgraph> = Vec::new();
    let mut sg_index: HashMap<String, usize> = HashMap::new();
    let mut subgraph_stack: Vec<usize> = Vec::new();

    for raw_line in iter {
        for stmt in split_statements(raw_line) {
            let stmt = stmt.trim();
            if stmt.is_empty() {
                continue;
            }
            let lower = stmt.to_ascii_lowercase();
            if lower.starts_with("subgraph ") || lower == "subgraph" {
                let rest = stmt[8..].trim();
                let sg_id = subgraphs.len();
                let (id, title) = parse_subgraph_header(rest, sg_id);
                let parent = subgraph_stack.last().copied();
                subgraphs.push(FlowSubgraph {
                    id: id.clone(),
                    title,
                    parent,
                });
                sg_index.insert(id, sg_id);
                subgraph_stack.push(sg_id);
                continue;
            }
            if lower == "end" {
                if subgraph_stack.pop().is_none() {
                    return Err(MermaidError::Parse(
                        "unexpected `end` without matching `subgraph`".into(),
                    ));
                }
                continue;
            }
            if lower.starts_with("direction ")
                || lower.starts_with("style ")
                || lower.starts_with("classdef ")
                || lower.starts_with("class ")
                || lower.starts_with("linkstyle ")
            {
                continue;
            }

            let active_sg = subgraph_stack.last().copied();
            parse_statement(
                stmt,
                active_sg,
                &mut nodes,
                &mut node_index,
                &sg_index,
                &mut edges,
            )?;
        }
    }

    if !subgraph_stack.is_empty() {
        return Err(MermaidError::Parse("unclosed `subgraph` block".into()));
    }
    if nodes.is_empty() {
        return Err(MermaidError::Parse(
            "flowchart contains no nodes or edges".into(),
        ));
    }

    Ok(FlowchartIr {
        direction,
        nodes,
        edges,
        subgraphs,
    })
}

pub fn render(source: &str) -> Result<String, MermaidError> {
    let ir = parse(source)?;
    Ok(layout(&ir))
}

pub(crate) fn render_lines(lines: &[String]) -> Result<String, MermaidError> {
    let ir = parse_lines(lines)?;
    Ok(layout(&ir))
}

fn split_statements(line: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut in_quotes = false;
    let mut bracket_depth = 0usize;
    for (idx, ch) in line.char_indices() {
        match ch {
            '"' => in_quotes = !in_quotes,
            '[' | '(' | '{' if !in_quotes => bracket_depth += 1,
            ']' | ')' | '}' if !in_quotes => bracket_depth = bracket_depth.saturating_sub(1),
            ';' if !in_quotes && bracket_depth == 0 => {
                out.push(&line[start..idx]);
                start = idx + 1;
            }
            _ => {}
        }
    }
    out.push(&line[start..]);
    out
}

fn parse_header(header: &str) -> Result<FlowDirection, MermaidError> {
    let mut parts = header.split_whitespace();
    let kw = parts.next().unwrap_or("");
    if !kw.eq_ignore_ascii_case("flowchart") && !kw.eq_ignore_ascii_case("graph") {
        return Err(MermaidError::Parse(format!(
            "expected `flowchart` or `graph` header, found `{kw}`"
        )));
    }
    let dir_token = parts.next().unwrap_or("TD").trim_end_matches(';');
    match dir_token.to_ascii_uppercase().as_str() {
        "TD" | "TB" => Ok(FlowDirection::Td),
        "BT" => Ok(FlowDirection::Bt),
        "LR" => Ok(FlowDirection::Lr),
        "RL" => Ok(FlowDirection::Rl),
        other => Err(MermaidError::Parse(format!(
            "unknown flowchart direction `{other}`"
        ))),
    }
}

fn parse_subgraph_header(rest: &str, sg_idx: usize) -> (String, String) {
    if rest.is_empty() {
        return (format!("__subgraph_{sg_idx}"), "Group".into());
    }
    if let (Some(l), Some(r)) = (rest.find('['), rest.rfind(']')) {
        if r > l {
            let raw_id = rest[..l].trim();
            let title = clean_label(&rest[l + 1..r]);
            let id = if raw_id.is_empty() {
                if title.is_empty() {
                    format!("__subgraph_{sg_idx}")
                } else {
                    title.clone()
                }
            } else {
                raw_id.to_owned()
            };
            let final_title = if title.is_empty() { id.clone() } else { title };
            return (id, final_title);
        }
    }
    let cleaned = clean_label(rest);
    if cleaned.is_empty() {
        (format!("__subgraph_{sg_idx}"), "Group".into())
    } else {
        (cleaned.clone(), cleaned)
    }
}

#[derive(Debug)]
struct ParsedOp {
    start: usize,
    end: usize,
    style: FlowEdgeStyle,
    head_start: FlowArrowHead,
    head_end: FlowArrowHead,
    inline_label: Option<String>,
}

fn parse_statement(
    stmt: &str,
    active_sg: Option<usize>,
    nodes: &mut Vec<FlowNode>,
    node_index: &mut HashMap<String, usize>,
    sg_index: &HashMap<String, usize>,
    edges: &mut Vec<FlowEdge>,
) -> Result<(), MermaidError> {
    let ops = find_edge_operators(stmt);
    if ops.is_empty() {
        for part in split_amp(stmt) {
            let trimmed = part.trim();
            if !trimmed.is_empty() {
                upsert_node(trimmed, active_sg, nodes, node_index)?;
            }
        }
        return Ok(());
    }

    let mut groups: Vec<Vec<FlowEndpoint>> = Vec::with_capacity(ops.len() + 1);
    let mut labels: Vec<String> = Vec::with_capacity(ops.len());
    let mut cursor = 0usize;

    for op in &ops {
        let left_raw = stmt[cursor..op.start].trim();
        let left_eps = parse_endpoint_group(left_raw, active_sg, nodes, node_index, sg_index)?;
        if left_eps.is_empty() {
            return Err(MermaidError::Parse(format!(
                "missing source node before edge in `{stmt}`"
            )));
        }
        groups.push(left_eps);
        cursor = op.end;

        let after = stmt[cursor..].trim_start();
        let ws = stmt[cursor..].len() - after.len();
        if let Some(after_pipe) = after.strip_prefix('|') {
            if let Some(close) = after_pipe.find('|') {
                labels.push(clean_label(&after_pipe[..close]));
                cursor += ws + 1 + close + 1;
            } else {
                return Err(MermaidError::Parse(format!(
                    "unclosed edge label `|` in `{stmt}`"
                )));
            }
        } else {
            labels.push(op.inline_label.clone().unwrap_or_default());
        }
    }

    let last_raw = stmt[cursor..].trim();
    let last_eps = parse_endpoint_group(last_raw, active_sg, nodes, node_index, sg_index)?;
    if last_eps.is_empty() {
        return Err(MermaidError::Parse(format!(
            "missing target node after edge in `{stmt}`"
        )));
    }
    groups.push(last_eps);

    for (idx, op) in ops.iter().enumerate() {
        let label = &labels[idx];
        for &from in &groups[idx] {
            for &to in &groups[idx + 1] {
                if edges.len() >= MAX_EDGES {
                    return Err(MermaidError::BudgetExceeded(format!(
                        "flowchart exceeds maximum of {MAX_EDGES} edges"
                    )));
                }
                edges.push(FlowEdge {
                    from,
                    to,
                    label: label.clone(),
                    style: op.style,
                    head_start: op.head_start,
                    head_end: op.head_end,
                });
            }
        }
    }

    Ok(())
}

fn parse_endpoint_group(
    raw: &str,
    active_sg: Option<usize>,
    nodes: &mut Vec<FlowNode>,
    node_index: &mut HashMap<String, usize>,
    sg_index: &HashMap<String, usize>,
) -> Result<Vec<FlowEndpoint>, MermaidError> {
    let mut eps = Vec::new();
    for part in split_amp(raw) {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            continue;
        }
        let token = trimmed.split(":::").next().unwrap_or(trimmed).trim();
        // If bare identifier matches a declared subgraph (and not an existing node),
        // target the subgraph directly instead of spawning a phantom node.
        if !token.contains(['[', '(', '{']) && !node_index.contains_key(token) {
            if let Some(&sg_id) = sg_index.get(token) {
                eps.push(FlowEndpoint::Subgraph(sg_id));
                continue;
            }
        }
        let node_id = upsert_node(trimmed, active_sg, nodes, node_index)?;
        eps.push(FlowEndpoint::Node(node_id));
    }
    Ok(eps)
}

fn split_amp(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut in_quotes = false;
    let mut depth = 0usize;
    for (i, ch) in s.char_indices() {
        match ch {
            '"' => in_quotes = !in_quotes,
            '[' | '(' | '{' if !in_quotes => depth += 1,
            ']' | ')' | '}' if !in_quotes => depth = depth.saturating_sub(1),
            '&' if !in_quotes && depth == 0 => {
                out.push(&s[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(&s[start..]);
    out
}

fn find_edge_operators(stmt: &str) -> Vec<ParsedOp> {
    let bytes = stmt.as_bytes();
    let mut ops = Vec::new();
    let mut i = 0usize;
    let mut in_quotes = false;
    let mut depth = 0usize;

    while i < bytes.len() {
        match bytes[i] {
            b'"' => {
                in_quotes = !in_quotes;
                i += 1;
                continue;
            }
            b'[' | b'(' | b'{' if !in_quotes => {
                depth += 1;
                i += 1;
                continue;
            }
            b']' | b')' | b'}' if !in_quotes => {
                depth = depth.saturating_sub(1);
                i += 1;
                continue;
            }
            _ if in_quotes || depth > 0 => {
                i += 1;
                continue;
            }
            _ => {}
        }

        let rest = &stmt[i..];

        // 1. Inline labeled forms: `-- text -->`, `-- text --->`, `-. text .->`, `== text ==>`, `== text ===>`.
        if let Some(op) = try_scan_inline_labeled_op(rest, i) {
            i = op.end;
            ops.push(op);
            continue;
        }

        // 2. Variable-length bare operators.
        // Only start an operator on `o`/`x` if preceded by whitespace (so node IDs
        // ending in `o` or `x` like `Foo--Bar` or `Box-->C` don't misparse).
        let prev_is_ws = i == 0 || bytes[i - 1].is_ascii_whitespace();
        if let Some(op) = try_scan_bare_op(rest, i, prev_is_ws) {
            i = op.end;
            ops.push(op);
            continue;
        }

        i += 1;
    }

    ops
}

fn try_scan_inline_labeled_op(rest: &str, base: usize) -> Option<ParsedOp> {
    // `-- label -->` / `-- label --->` / `-- label ---`
    if let Some(after) = rest.strip_prefix("-- ") {
        for (tail, head_end) in [
            (" -->", FlowArrowHead::Arrow),
            (" ---", FlowArrowHead::None),
        ] {
            if let Some(rel) = after.find(tail) {
                let mut end_rel = rel + tail.len();
                // Consume extra `-` and optional `>` for `--->`, `---->`
                let tail_bytes = after.as_bytes();
                let mut final_head = head_end;
                if head_end == FlowArrowHead::None {
                    while end_rel < tail_bytes.len() && tail_bytes[end_rel] == b'-' {
                        end_rel += 1;
                    }
                    if tail_bytes.get(end_rel) == Some(&b'>') {
                        final_head = FlowArrowHead::Arrow;
                        end_rel += 1;
                    }
                }
                return Some(ParsedOp {
                    start: base,
                    end: base + 3 + end_rel,
                    style: FlowEdgeStyle::Solid,
                    head_start: FlowArrowHead::None,
                    head_end: final_head,
                    inline_label: Some(clean_label(&after[..rel])),
                });
            }
        }
    }
    // `-. label .->` / `-. label .-`
    if let Some(after) = rest.strip_prefix("-. ") {
        for (tail, head_end) in [(" .->", FlowArrowHead::Arrow), (" .-", FlowArrowHead::None)] {
            if let Some(rel) = after.find(tail) {
                return Some(ParsedOp {
                    start: base,
                    end: base + 3 + rel + tail.len(),
                    style: FlowEdgeStyle::Dotted,
                    head_start: FlowArrowHead::None,
                    head_end,
                    inline_label: Some(clean_label(&after[..rel])),
                });
            }
        }
    }
    // `== label ==>` / `== label ===>` / `== label ===`
    if let Some(after) = rest.strip_prefix("== ") {
        if let Some(rel) = after.find(" ==") {
            let mut end_rel = rel + 3;
            let b = after.as_bytes();
            while end_rel < b.len() && b[end_rel] == b'=' {
                end_rel += 1;
            }
            let head_end = if b.get(end_rel) == Some(&b'>') {
                end_rel += 1;
                FlowArrowHead::Arrow
            } else {
                FlowArrowHead::None
            };
            if end_rel > rel + 3 || head_end == FlowArrowHead::Arrow {
                return Some(ParsedOp {
                    start: base,
                    end: base + 3 + end_rel,
                    style: FlowEdgeStyle::Thick,
                    head_start: FlowArrowHead::None,
                    head_end,
                    inline_label: Some(clean_label(&after[..rel])),
                });
            }
        }
    }
    None
}

fn try_scan_bare_op(rest: &str, base: usize, prev_is_ws: bool) -> Option<ParsedOp> {
    let bytes = rest.as_bytes();
    if bytes.len() < 3 {
        return None;
    }

    // Invisible link: `~~~`, `~~~~`, ...
    if bytes[0] == b'~' {
        let mut n = 0;
        while n < bytes.len() && bytes[n] == b'~' {
            n += 1;
        }
        if n >= 3 {
            return Some(ParsedOp {
                start: base,
                end: base + n,
                style: FlowEdgeStyle::Invisible,
                head_start: FlowArrowHead::None,
                head_end: FlowArrowHead::None,
                inline_label: None,
            });
        }
        return None;
    }

    // Determine optional left marker (`<`, `o`, `x`)
    let (head_start, body_start) = match bytes[0] {
        b'<' => (FlowArrowHead::Arrow, 1),
        b'o' if prev_is_ws && bytes.get(1) == Some(&b'-') => (FlowArrowHead::Circle, 1),
        b'x' if prev_is_ws && bytes.get(1) == Some(&b'-') => (FlowArrowHead::Cross, 1),
        _ => (FlowArrowHead::None, 0),
    };

    if body_start >= bytes.len() {
        return None;
    }

    // Thick arrow: `==>`, `===>`, `====>`, `===`, `<==>`, `<===>`
    if bytes[body_start] == b'=' {
        let mut j = body_start;
        while j < bytes.len() && bytes[j] == b'=' {
            j += 1;
        }
        let eq_count = j - body_start;
        let head_end = if bytes.get(j) == Some(&b'>') {
            j += 1;
            FlowArrowHead::Arrow
        } else {
            FlowArrowHead::None
        };
        if (eq_count >= 2 && (head_end != FlowArrowHead::None || head_start != FlowArrowHead::None))
            || eq_count >= 3
        {
            return Some(ParsedOp {
                start: base,
                end: base + j,
                style: FlowEdgeStyle::Thick,
                head_start,
                head_end,
                inline_label: None,
            });
        }
        return None;
    }

    // Dotted arrow: `-.->`, `-..->`, `-.-`, `-..-`, `<-.->`, `-.o`, `-.x`
    if bytes[body_start] == b'-' && bytes.get(body_start + 1) == Some(&b'.') {
        let mut j = body_start + 1;
        while j < bytes.len() && matches!(bytes[j], b'.' | b'-') {
            j += 1;
        }
        let head_end = match bytes.get(j) {
            Some(b'>') => {
                j += 1;
                FlowArrowHead::Arrow
            }
            Some(b'o') if is_word_boundary(bytes.get(j + 1)) => {
                j += 1;
                FlowArrowHead::Circle
            }
            Some(b'x') if is_word_boundary(bytes.get(j + 1)) => {
                j += 1;
                FlowArrowHead::Cross
            }
            _ => FlowArrowHead::None,
        };
        if j >= body_start + 3 {
            return Some(ParsedOp {
                start: base,
                end: base + j,
                style: FlowEdgeStyle::Dotted,
                head_start,
                head_end,
                inline_label: None,
            });
        }
        return None;
    }

    // Solid arrow: `-->`, `--->`, `---->`, `---`, `<-->`, `--o`, `---o`, `o--o`, `--x`, `x--x`
    if bytes[body_start] == b'-' {
        let mut j = body_start;
        while j < bytes.len() && bytes[j] == b'-' {
            j += 1;
        }
        let dash_count = j - body_start;
        if dash_count < 2 {
            return None;
        }
        let head_end = match bytes.get(j) {
            Some(b'>') => {
                j += 1;
                FlowArrowHead::Arrow
            }
            Some(b'o') if is_word_boundary(bytes.get(j + 1)) => {
                j += 1;
                FlowArrowHead::Circle
            }
            Some(b'x') if is_word_boundary(bytes.get(j + 1)) => {
                j += 1;
                FlowArrowHead::Cross
            }
            _ => FlowArrowHead::None,
        };
        if head_end != FlowArrowHead::None || head_start != FlowArrowHead::None || dash_count >= 3 {
            return Some(ParsedOp {
                start: base,
                end: base + j,
                style: FlowEdgeStyle::Solid,
                head_start,
                head_end,
                inline_label: None,
            });
        }
    }

    None
}

fn is_word_boundary(next: Option<&u8>) -> bool {
    match next {
        None => true,
        Some(&b) => b.is_ascii_whitespace() || matches!(b, b'|' | b';'),
    }
}

fn upsert_node(
    raw: &str,
    active_sg: Option<usize>,
    nodes: &mut Vec<FlowNode>,
    index: &mut HashMap<String, usize>,
) -> Result<usize, MermaidError> {
    let token = raw.split(":::").next().unwrap_or(raw).trim();
    let (id, label_opt, shape_opt) = parse_node_token(token)?;

    if let Some(&existing) = index.get(&id) {
        if let Some(lbl) = label_opt {
            nodes[existing].label = lbl;
        }
        if let Some(sh) = shape_opt {
            nodes[existing].shape = sh;
        }
        if nodes[existing].subgraph.is_none() {
            nodes[existing].subgraph = active_sg;
        }
        return Ok(existing);
    }

    if nodes.len() >= MAX_NODES {
        return Err(MermaidError::BudgetExceeded(format!(
            "flowchart exceeds maximum of {MAX_NODES} nodes"
        )));
    }
    let idx = nodes.len();
    let label = label_opt.unwrap_or_else(|| id.clone());
    let shape = shape_opt.unwrap_or(FlowNodeShape::Rect);
    nodes.push(FlowNode {
        id: id.clone(),
        label,
        shape,
        subgraph: active_sg,
    });
    index.insert(id, idx);
    Ok(idx)
}

fn parse_node_token(
    token: &str,
) -> Result<(String, Option<String>, Option<FlowNodeShape>), MermaidError> {
    let delim_pos = token.find(['[', '(', '{']);
    let Some(pos) = delim_pos else {
        let id = token.trim();
        if id.is_empty()
            || !id
                .chars()
                .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.'))
        {
            return Err(MermaidError::Parse(format!(
                "invalid flowchart node identifier `{token}`"
            )));
        }
        return Ok((id.to_owned(), None, None));
    };

    let id = token[..pos].trim();
    if id.is_empty() {
        return Err(MermaidError::Parse(format!(
            "missing node identifier before shape in `{token}`"
        )));
    }
    let rest = token[pos..].trim();

    let pairs: &[(&str, &str, FlowNodeShape)] = &[
        ("(((", ")))", FlowNodeShape::Circle),
        ("([", "])", FlowNodeShape::Stadium),
        ("[(", ")]", FlowNodeShape::Database),
        ("((", "))", FlowNodeShape::Circle),
        ("[[", "]]", FlowNodeShape::Subroutine),
        ("{{", "}}", FlowNodeShape::Hexagon),
        ("[/", "/]", FlowNodeShape::Rect),
        ("[\\", "\\]", FlowNodeShape::Rect),
        ("[/", "\\]", FlowNodeShape::Rect),
        ("[\\", "/]", FlowNodeShape::Rect),
        ("[", "]", FlowNodeShape::Rect),
        ("(", ")", FlowNodeShape::Rounded),
        ("{", "}", FlowNodeShape::Diamond),
    ];

    for &(open, close, shape) in pairs {
        if rest.starts_with(open) && rest.ends_with(close) && rest.len() >= open.len() + close.len()
        {
            let inner = &rest[open.len()..rest.len() - close.len()];
            let label = clean_label(inner);
            let final_label = if label.is_empty() {
                id.to_owned()
            } else {
                label
            };
            return Ok((id.to_owned(), Some(final_label), Some(shape)));
        }
    }

    Err(MermaidError::Parse(format!(
        "unclosed or malformed node shape in `{token}`"
    )))
}

#[derive(Clone, Copy)]
struct BoxRect {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

fn subgraph_descendant_nodes(
    sg_idx: usize,
    nodes: &[FlowNode],
    subgraphs: &[FlowSubgraph],
) -> Vec<usize> {
    // Collect `sg_idx` and all descendant subgraphs.
    let mut allowed = HashSet::new();
    allowed.insert(sg_idx);
    let mut changed = true;
    while changed {
        changed = false;
        for (idx, sg) in subgraphs.iter().enumerate() {
            if let Some(p) = sg.parent {
                if allowed.contains(&p) && allowed.insert(idx) {
                    changed = true;
                }
            }
        }
    }
    nodes
        .iter()
        .enumerate()
        .filter_map(|(i, n)| n.subgraph.filter(|sg| allowed.contains(sg)).map(|_| i))
        .collect()
}

pub fn layout(ir: &FlowchartIr) -> String {
    let direction = ir.direction;
    let nodes = &ir.nodes;
    let edges = &ir.edges;
    let subgraphs = &ir.subgraphs;
    let n = nodes.len();

    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut indeg = vec![0usize; n];
    for e in edges {
        let from_nodes = match e.from {
            FlowEndpoint::Node(u) => vec![u],
            FlowEndpoint::Subgraph(sg) => subgraph_descendant_nodes(sg, nodes, subgraphs),
        };
        let to_nodes = match e.to {
            FlowEndpoint::Node(v) => vec![v],
            FlowEndpoint::Subgraph(sg) => subgraph_descendant_nodes(sg, nodes, subgraphs),
        };
        for &u in &from_nodes {
            for &v in &to_nodes {
                if u != v {
                    adj[u].push(v);
                    indeg[v] += 1;
                }
            }
        }
    }

    // Kahn-based longest-path rank assignment (handles cycles safely).
    let mut rank = vec![0usize; n];
    let mut q: VecDeque<usize> = VecDeque::new();
    for (i, &deg) in indeg.iter().enumerate() {
        if deg == 0 {
            q.push_back(i);
        }
    }
    let mut visited = HashSet::new();
    while let Some(u) = q.pop_front() {
        visited.insert(u);
        for &v in &adj[u] {
            if rank[v] <= rank[u] {
                rank[v] = (rank[u] + 1).min(n);
            }
            indeg[v] = indeg[v].saturating_sub(1);
            if indeg[v] == 0 {
                q.push_back(v);
            }
        }
    }
    for i in 0..n {
        if !visited.contains(&i) {
            let max_pred = edges
                .iter()
                .filter_map(|e| match (e.from, e.to) {
                    (FlowEndpoint::Node(u), FlowEndpoint::Node(v)) if v == i && u != i => {
                        Some(rank[u])
                    }
                    _ => None,
                })
                .max()
                .unwrap_or(0);
            rank[i] = (max_pred + 1).min(n);
        }
    }

    let max_rank = rank.iter().copied().max().unwrap_or(0);
    let mut layers: Vec<Vec<usize>> = vec![Vec::new(); max_rank + 1];
    for (i, &r) in rank.iter().enumerate() {
        layers[r].push(i);
    }
    if matches!(direction, FlowDirection::Bt | FlowDirection::Rl) {
        layers.reverse();
    }

    // Compute natural box dimensions per node (accounting for multiline labels).
    let mut dims: Vec<(f64, f64)> = Vec::with_capacity(n);
    for node in nodes {
        let (tw, th) = estimate_multiline_text_size(&node.label, 13.0, 17.0);
        let (w, h) = match node.shape {
            FlowNodeShape::Diamond => ((tw + 52.0).max(96.0), (th + 36.0).max(56.0)),
            FlowNodeShape::Circle => {
                let d = (tw.max(th) + 30.0).max(56.0);
                (d, d)
            }
            FlowNodeShape::Hexagon => ((tw + 44.0).max(108.0), (th + 24.0).max(44.0)),
            FlowNodeShape::Database => ((tw + 36.0).max(112.0), (th + 30.0).max(50.0)),
            _ => ((tw + 32.0).max(104.0), (th + 22.0).max(42.0)),
        };
        dims.push((w, h));
    }

    let horizontal = matches!(direction, FlowDirection::Lr | FlowDirection::Rl);
    let max_sg_depth = subgraphs
        .iter()
        .enumerate()
        .map(|(idx, _)| subgraph_depth(idx, subgraphs) + 1)
        .max()
        .unwrap_or(0);
    let pad = 32.0 + (max_sg_depth as f64) * 14.0;
    let gap_main = 64.0;
    let gap_cross = 36.0;

    let mut rects = vec![
        BoxRect {
            x: 0.0,
            y: 0.0,
            w: 0.0,
            h: 0.0,
        };
        n
    ];

    let (canvas_w, canvas_h) = if !horizontal {
        let layer_widths: Vec<f64> = layers
            .iter()
            .map(|layer| {
                let sum: f64 = layer.iter().map(|&i| dims[i].0).sum();
                sum + gap_cross * (layer.len().saturating_sub(1) as f64)
            })
            .collect();
        let max_w = layer_widths.iter().copied().fold(0.0_f64, f64::max);
        let total_w = max_w + pad * 2.0;
        let mut y = pad;
        for (li, layer) in layers.iter().enumerate() {
            let lh = layer.iter().map(|&i| dims[i].1).fold(42.0_f64, f64::max);
            let mut x = (total_w - layer_widths[li]) / 2.0;
            for &i in layer {
                let (w, h) = dims[i];
                rects[i] = BoxRect {
                    x,
                    y: y + (lh - h) / 2.0,
                    w,
                    h,
                };
                x += w + gap_cross;
            }
            y += lh + gap_main;
        }
        (total_w, y - gap_main + pad)
    } else {
        let layer_heights: Vec<f64> = layers
            .iter()
            .map(|layer| {
                let sum: f64 = layer.iter().map(|&i| dims[i].1).sum();
                sum + gap_cross * (layer.len().saturating_sub(1) as f64)
            })
            .collect();
        let max_h = layer_heights.iter().copied().fold(0.0_f64, f64::max);
        let total_h = max_h + pad * 2.0;
        let mut x = pad;
        for (li, layer) in layers.iter().enumerate() {
            let lw = layer.iter().map(|&i| dims[i].0).fold(104.0_f64, f64::max);
            let mut y = (total_h - layer_heights[li]) / 2.0;
            for &i in layer {
                let (w, h) = dims[i];
                rects[i] = BoxRect {
                    x: x + (lw - w) / 2.0,
                    y,
                    w,
                    h,
                };
                y += h + gap_cross;
            }
            x += lw + gap_main;
        }
        (x - gap_main + pad, total_h)
    };

    // Compute nested subgraph bounding boxes bottom-up (innermost first).
    let mut sg_rects: Vec<Option<BoxRect>> = vec![None; subgraphs.len()];
    let mut sg_order: Vec<usize> = (0..subgraphs.len()).collect();
    sg_order.sort_by_key(|&idx| std::cmp::Reverse(subgraph_depth(idx, subgraphs)));

    for &sg_idx in &sg_order {
        let mut members: Vec<BoxRect> = nodes
            .iter()
            .enumerate()
            .filter(|(_, node)| node.subgraph == Some(sg_idx))
            .map(|(i, _)| rects[i])
            .collect();
        for (child_idx, child_sg) in subgraphs.iter().enumerate() {
            if child_sg.parent == Some(sg_idx) {
                if let Some(child_rect) = sg_rects[child_idx] {
                    members.push(child_rect);
                }
            }
        }
        if members.is_empty() {
            continue;
        }
        let min_x = (members.iter().map(|r| r.x).fold(f64::INFINITY, f64::min) - 16.0).max(4.0);
        let min_y = (members.iter().map(|r| r.y).fold(f64::INFINITY, f64::min) - 28.0).max(4.0);
        let max_x = members
            .iter()
            .map(|r| r.x + r.w)
            .fold(f64::NEG_INFINITY, f64::max)
            + 16.0;
        let max_y = members
            .iter()
            .map(|r| r.y + r.h)
            .fold(f64::NEG_INFINITY, f64::max)
            + 16.0;
        sg_rects[sg_idx] = Some(BoxRect {
            x: min_x,
            y: min_y,
            w: (max_x - min_x).max(40.0),
            h: (max_y - min_y).max(40.0),
        });
    }

    let mut final_w = canvas_w;
    let mut final_h = canvas_h;
    for r in sg_rects.iter().flatten() {
        final_w = final_w.max(r.x + r.w + 12.0);
        final_h = final_h.max(r.y + r.h + 12.0);
    }

    let mut svg = SvgBuilder::new(
        final_w,
        final_h,
        format!(
            "Flowchart with {} nodes and {} edges",
            nodes.len(),
            edges.len()
        ),
    );

    // 1. Subgraph containers (outermost first so nested subgraphs render on top)
    let mut draw_order: Vec<usize> = (0..subgraphs.len()).collect();
    draw_order.sort_by_key(|&idx| subgraph_depth(idx, subgraphs));
    for sg_idx in draw_order {
        let Some(r) = sg_rects[sg_idx] else {
            continue;
        };
        svg.rect(r.x, r.y, r.w, r.h, 8.0, "md-subgraph");
        svg.text(
            r.x + 12.0,
            r.y + 14.0,
            &subgraphs[sg_idx].title,
            "start",
            "md-subgraph-title",
        );
    }

    // 2. Edges
    for e in edges {
        if e.style == FlowEdgeStyle::Invisible {
            continue;
        }
        let Some(a) = endpoint_rect(e.from, &rects, &sg_rects) else {
            continue;
        };
        let Some(b) = endpoint_rect(e.to, &rects, &sg_rects) else {
            continue;
        };
        let edge_class = match e.style {
            FlowEdgeStyle::Solid => "md-edge",
            FlowEdgeStyle::Dotted => "md-edge md-edge-dashed",
            FlowEdgeStyle::Thick => "md-edge md-edge-thick",
            FlowEdgeStyle::Invisible => continue,
        };
        if e.from == e.to {
            let sx = a.x + a.w;
            let sy = a.y + a.h * 0.35;
            let ex = a.x + a.w;
            let ey = a.y + a.h * 0.7;
            let cx = sx + 28.0;
            let d = format!(
                "M {} {} C {} {}, {} {}, {} {}",
                fmt_num(sx),
                fmt_num(sy),
                fmt_num(cx),
                fmt_num(sy - 12.0),
                fmt_num(cx),
                fmt_num(ey + 12.0),
                fmt_num(ex),
                fmt_num(ey),
            );
            svg.path(&d, edge_class);
            draw_flow_head(&mut svg, cx, ey, ex, ey, e.head_end);
            if !e.label.is_empty() {
                svg.edge_label(cx + 12.0, (sy + ey) / 2.0, &e.label);
            }
            continue;
        }

        let (x1, y1, x2, y2) = connect_boxes(a, b, horizontal);
        let mid_x = (x1 + x2) / 2.0;
        let mid_y = (y1 + y2) / 2.0;

        let d = if !horizontal {
            format!(
                "M {} {} C {} {}, {} {}, {} {}",
                fmt_num(x1),
                fmt_num(y1),
                fmt_num(x1),
                fmt_num(mid_y),
                fmt_num(x2),
                fmt_num(mid_y),
                fmt_num(x2),
                fmt_num(y2),
            )
        } else {
            format!(
                "M {} {} C {} {}, {} {}, {} {}",
                fmt_num(x1),
                fmt_num(y1),
                fmt_num(mid_x),
                fmt_num(y1),
                fmt_num(mid_x),
                fmt_num(y2),
                fmt_num(x2),
                fmt_num(y2),
            )
        };
        svg.path(&d, edge_class);

        let (tx_end, ty_end) = if !horizontal {
            (x2, mid_y)
        } else {
            (mid_x, y2)
        };
        draw_flow_head(&mut svg, tx_end, ty_end, x2, y2, e.head_end);

        let (tx_start, ty_start) = if !horizontal {
            (x1, mid_y)
        } else {
            (mid_x, y1)
        };
        draw_flow_head(&mut svg, tx_start, ty_start, x1, y1, e.head_start);

        if !e.label.is_empty() {
            svg.edge_label(mid_x, mid_y, &e.label);
        }
    }

    // 3. Nodes
    for (i, node) in nodes.iter().enumerate() {
        let r = rects[i];
        let cx = r.x + r.w / 2.0;
        let cy = r.y + r.h / 2.0;
        match node.shape {
            FlowNodeShape::Rect => svg.rect(r.x, r.y, r.w, r.h, 5.0, "md-node"),
            FlowNodeShape::Rounded => svg.rect(r.x, r.y, r.w, r.h, 12.0, "md-node"),
            FlowNodeShape::Stadium => svg.rect(r.x, r.y, r.w, r.h, r.h / 2.0, "md-node"),
            FlowNodeShape::Circle => svg.circle(cx, cy, r.w / 2.0, "md-node"),
            FlowNodeShape::Diamond => {
                svg.polygon(
                    &[(cx, r.y), (r.x + r.w, cy), (cx, r.y + r.h), (r.x, cy)],
                    "md-node md-node-accent",
                );
            }
            FlowNodeShape::Hexagon => {
                let inset = 14.0;
                svg.polygon(
                    &[
                        (r.x + inset, r.y),
                        (r.x + r.w - inset, r.y),
                        (r.x + r.w, cy),
                        (r.x + r.w - inset, r.y + r.h),
                        (r.x + inset, r.y + r.h),
                        (r.x, cy),
                    ],
                    "md-node",
                );
            }
            FlowNodeShape::Subroutine => {
                svg.rect(r.x, r.y, r.w, r.h, 4.0, "md-node");
                svg.line(r.x + 8.0, r.y, r.x + 8.0, r.y + r.h, "md-node-divider");
                svg.line(
                    r.x + r.w - 8.0,
                    r.y,
                    r.x + r.w - 8.0,
                    r.y + r.h,
                    "md-node-divider",
                );
            }
            FlowNodeShape::Database => {
                svg.rect(r.x, r.y + 6.0, r.w, r.h - 12.0, 6.0, "md-node");
                let cap_d = format!(
                    "M {} {} Q {} {} {} {}",
                    fmt_num(r.x),
                    fmt_num(r.y + 10.0),
                    fmt_num(cx),
                    fmt_num(r.y + 18.0),
                    fmt_num(r.x + r.w),
                    fmt_num(r.y + 10.0),
                );
                svg.path(&cap_d, "md-node-divider");
            }
        }
        svg.text(cx, cy, &node.label, "middle", "md-label");
    }

    svg.finish()
}

fn subgraph_depth(mut sg_idx: usize, subgraphs: &[FlowSubgraph]) -> usize {
    let mut depth = 0usize;
    while let Some(parent) = subgraphs[sg_idx].parent {
        depth += 1;
        sg_idx = parent;
        if depth > subgraphs.len() {
            break;
        }
    }
    depth
}

fn endpoint_rect(
    ep: FlowEndpoint,
    node_rects: &[BoxRect],
    sg_rects: &[Option<BoxRect>],
) -> Option<BoxRect> {
    match ep {
        FlowEndpoint::Node(i) => node_rects.get(i).copied(),
        FlowEndpoint::Subgraph(sg) => sg_rects.get(sg).copied().flatten(),
    }
}

fn draw_flow_head(svg: &mut SvgBuilder, x1: f64, y1: f64, x2: f64, y2: f64, head: FlowArrowHead) {
    match head {
        FlowArrowHead::None => {}
        FlowArrowHead::Arrow => svg.arrowhead(x1, y1, x2, y2, 8.0, "md-arrow"),
        FlowArrowHead::Circle => svg.circle(x2, y2, 4.0, "md-er-circle"),
        FlowArrowHead::Cross => {
            let s = 4.5;
            svg.line(x2 - s, y2 - s, x2 + s, y2 + s, "md-edge");
            svg.line(x2 - s, y2 + s, x2 + s, y2 - s, "md-edge");
        }
    }
}

fn connect_boxes(a: BoxRect, b: BoxRect, horizontal: bool) -> (f64, f64, f64, f64) {
    let acx = a.x + a.w / 2.0;
    let acy = a.y + a.h / 2.0;
    let bcx = b.x + b.w / 2.0;
    let bcy = b.y + b.h / 2.0;

    if !horizontal {
        if bcy >= acy {
            (acx, a.y + a.h, bcx, b.y)
        } else {
            (acx, a.y, bcx, b.y + b.h)
        }
    } else if bcx >= acx {
        (a.x + a.w, acy, b.x, bcy)
    } else {
        (a.x, acy, b.x + b.w, bcy)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_variable_length_arrows_and_invisible_edges() {
        let src = "\
flowchart LR
    A ===>|CoW| B
    B ----> C
    C --o D
    D --x E
    E ~~~ F
";
        let ir = parse(src).expect("variable-length arrows should parse");
        assert_eq!(ir.nodes.len(), 6);
        assert_eq!(ir.edges.len(), 5);
        assert_eq!(ir.edges[0].style, FlowEdgeStyle::Thick);
        assert_eq!(ir.edges[0].label, "CoW");
        assert_eq!(ir.edges[1].style, FlowEdgeStyle::Solid);
        assert_eq!(ir.edges[2].head_end, FlowArrowHead::Circle);
        assert_eq!(ir.edges[3].head_end, FlowArrowHead::Cross);
        assert_eq!(ir.edges[4].style, FlowEdgeStyle::Invisible);
    }

    #[test]
    fn parses_nested_subgraphs_and_subgraph_targeted_edges_without_phantom_nodes() {
        let src = "\
flowchart TB
    subgraph Outer[\"Integrations\"]
        subgraph InnerA[\"Manvi\"]
            M1[Sidecar]
        end
        subgraph InnerB[\"DevCouncil\"]
            D1[CLI]
        end
    end
    Core[Backend] --> InnerA
    Core --> InnerB
";
        let ir = parse(src).expect("nested subgraphs and subgraph edges should parse");
        assert_eq!(ir.subgraphs.len(), 3);
        assert_eq!(ir.subgraphs[0].parent, None);
        assert_eq!(ir.subgraphs[1].parent, Some(0));
        assert_eq!(ir.subgraphs[2].parent, Some(0));
        // Only M1, D1, Core should be nodes — no phantom InnerA/InnerB nodes!
        let node_ids: Vec<&str> = ir.nodes.iter().map(|n| n.id.as_str()).collect();
        assert_eq!(node_ids, vec!["M1", "D1", "Core"]);
        assert_eq!(ir.edges[0].to, FlowEndpoint::Subgraph(1));
        assert_eq!(ir.edges[1].to, FlowEndpoint::Subgraph(2));

        let svg = layout(&ir);
        assert!(svg.contains("Integrations"));
        assert!(svg.contains("Manvi"));
        assert!(svg.contains("DevCouncil"));
    }
}
