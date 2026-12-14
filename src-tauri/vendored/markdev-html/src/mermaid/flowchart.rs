//! Pure-Rust Mermaid Flowchart (`flowchart` / `graph`) parser and layered SVG layout.

use std::collections::{HashMap, HashSet, VecDeque};

use super::svg::{clean_label, estimate_text_width, fmt_num, SvgBuilder};
use super::{MermaidError, MAX_EDGES, MAX_NODES};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Direction {
    Td,
    Bt,
    Lr,
    Rl,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NodeShape {
    Rect,
    Rounded,
    Stadium,
    Database,
    Circle,
    Diamond,
    Hexagon,
    Subroutine,
}

#[derive(Clone, Debug)]
struct FlowNode {
    label: String,
    shape: NodeShape,
    subgraph: Option<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EdgeStyle {
    Solid,
    Dotted,
    Thick,
}

#[derive(Clone, Debug)]
struct FlowEdge {
    from: usize,
    to: usize,
    label: String,
    style: EdgeStyle,
    arrow_end: bool,
    arrow_start: bool,
}

#[derive(Clone, Debug)]
struct Subgraph {
    title: String,
}

pub fn render(source: &str) -> Result<String, MermaidError> {
    let mut lines = source
        .lines()
        .map(strip_comment)
        .map(str::trim)
        .filter(|l| !l.is_empty());

    let header = lines
        .next()
        .ok_or_else(|| MermaidError::Parse("empty flowchart diagram".into()))?;
    let direction = parse_header(header)?;

    let mut nodes: Vec<FlowNode> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    let mut edges: Vec<FlowEdge> = Vec::new();
    let mut subgraphs: Vec<Subgraph> = Vec::new();
    let mut subgraph_stack: Vec<usize> = Vec::new();

    for raw_line in lines {
        for stmt in split_statements(raw_line) {
            let stmt = stmt.trim();
            if stmt.is_empty() {
                continue;
            }
            let lower = stmt.to_ascii_lowercase();
            if lower.starts_with("subgraph ") || lower == "subgraph" {
                let rest = stmt[8..].trim();
                let title = parse_subgraph_title(rest);
                let sg_id = subgraphs.len();
                subgraphs.push(Subgraph { title });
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
                // Styling directives are non-structural; ignore safely.
                continue;
            }

            let active_sg = subgraph_stack.last().copied();
            parse_statement(stmt, active_sg, &mut nodes, &mut index, &mut edges)?;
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

    Ok(layout_and_draw(direction, &nodes, &edges, &subgraphs))
}

fn strip_comment(line: &str) -> &str {
    match line.find("%%") {
        Some(pos) => &line[..pos],
        None => line,
    }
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

fn parse_header(header: &str) -> Result<Direction, MermaidError> {
    let mut parts = header.split_whitespace();
    let kw = parts.next().unwrap_or("");
    if !kw.eq_ignore_ascii_case("flowchart") && !kw.eq_ignore_ascii_case("graph") {
        return Err(MermaidError::Parse(format!(
            "expected `flowchart` or `graph` header, found `{kw}`"
        )));
    }
    let dir_token = parts.next().unwrap_or("TD").trim_end_matches(';');
    match dir_token.to_ascii_uppercase().as_str() {
        "TD" | "TB" => Ok(Direction::Td),
        "BT" => Ok(Direction::Bt),
        "LR" => Ok(Direction::Lr),
        "RL" => Ok(Direction::Rl),
        other => Err(MermaidError::Parse(format!(
            "unknown flowchart direction `{other}`"
        ))),
    }
}

fn parse_subgraph_title(rest: &str) -> String {
    if rest.is_empty() {
        return "Group".into();
    }
    if let (Some(l), Some(r)) = (rest.find('['), rest.rfind(']')) {
        if r > l {
            return clean_label(&rest[l + 1..r]);
        }
    }
    clean_label(rest)
}

#[derive(Debug)]
struct ParsedOp {
    start: usize,
    end: usize,
    style: EdgeStyle,
    arrow_start: bool,
    arrow_end: bool,
    inline_label: Option<String>,
}

fn parse_statement(
    stmt: &str,
    active_sg: Option<usize>,
    nodes: &mut Vec<FlowNode>,
    index: &mut HashMap<String, usize>,
    edges: &mut Vec<FlowEdge>,
) -> Result<(), MermaidError> {
    let ops = find_edge_operators(stmt);
    if ops.is_empty() {
        // Standalone node declaration(s) separated by `&`.
        for part in split_amp(stmt) {
            let trimmed = part.trim();
            if !trimmed.is_empty() {
                upsert_node(trimmed, active_sg, nodes, index)?;
            }
        }
        return Ok(());
    }

    // Collect node-group slices between operators.
    let mut groups: Vec<Vec<usize>> = Vec::with_capacity(ops.len() + 1);
    let mut labels: Vec<String> = Vec::with_capacity(ops.len());
    let mut cursor = 0usize;

    for op in &ops {
        let left_raw = stmt[cursor..op.start].trim();
        let left_ids = parse_node_group(left_raw, active_sg, nodes, index)?;
        if left_ids.is_empty() {
            return Err(MermaidError::Parse(format!(
                "missing source node before edge in `{stmt}`"
            )));
        }
        groups.push(left_ids);
        cursor = op.end;

        // Check for `|label|` immediately after operator.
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
    let last_ids = parse_node_group(last_raw, active_sg, nodes, index)?;
    if last_ids.is_empty() {
        return Err(MermaidError::Parse(format!(
            "missing target node after edge in `{stmt}`"
        )));
    }
    groups.push(last_ids);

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
                    arrow_end: op.arrow_end,
                    arrow_start: op.arrow_start,
                });
            }
        }
    }

    Ok(())
}

fn parse_node_group(
    raw: &str,
    active_sg: Option<usize>,
    nodes: &mut Vec<FlowNode>,
    index: &mut HashMap<String, usize>,
) -> Result<Vec<usize>, MermaidError> {
    let mut ids = Vec::new();
    for part in split_amp(raw) {
        let trimmed = part.trim();
        if !trimmed.is_empty() {
            ids.push(upsert_node(trimmed, active_sg, nodes, index)?);
        }
    }
    Ok(ids)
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
        // Check labeled inline forms first: `-- text -->`, `-. text .->`, `== text ==>`.
        if let Some(after) = rest.strip_prefix("-- ") {
            if let Some(rel) = after.find(" -->") {
                let label = clean_label(&after[..rel]);
                ops.push(ParsedOp {
                    start: i,
                    end: i + 3 + rel + 4,
                    style: EdgeStyle::Solid,
                    arrow_start: false,
                    arrow_end: true,
                    inline_label: Some(label),
                });
                i += 3 + rel + 4;
                continue;
            }
        }
        if let Some(after) = rest.strip_prefix("-. ") {
            if let Some(rel) = after.find(" .->") {
                let label = clean_label(&after[..rel]);
                ops.push(ParsedOp {
                    start: i,
                    end: i + 3 + rel + 4,
                    style: EdgeStyle::Dotted,
                    arrow_start: false,
                    arrow_end: true,
                    inline_label: Some(label),
                });
                i += 3 + rel + 4;
                continue;
            }
        }
        if let Some(after) = rest.strip_prefix("== ") {
            if let Some(rel) = after.find(" ==>") {
                let label = clean_label(&after[..rel]);
                ops.push(ParsedOp {
                    start: i,
                    end: i + 3 + rel + 4,
                    style: EdgeStyle::Thick,
                    arrow_start: false,
                    arrow_end: true,
                    inline_label: Some(label),
                });
                i += 3 + rel + 4;
                continue;
            }
        }

        // Standard arrow tokens, longest first.
        let candidates: &[(&str, EdgeStyle, bool, bool)] = &[
            ("<-->", EdgeStyle::Solid, true, true),
            ("<-.->", EdgeStyle::Dotted, true, true),
            ("<==>", EdgeStyle::Thick, true, true),
            ("-.->", EdgeStyle::Dotted, false, true),
            ("-.-", EdgeStyle::Dotted, false, false),
            ("==>", EdgeStyle::Thick, false, true),
            ("===", EdgeStyle::Thick, false, false),
            ("-->", EdgeStyle::Solid, false, true),
            ("---", EdgeStyle::Solid, false, false),
        ];
        let mut matched = false;
        for &(tok, style, arrow_start, arrow_end) in candidates {
            if rest.starts_with(tok) {
                ops.push(ParsedOp {
                    start: i,
                    end: i + tok.len(),
                    style,
                    arrow_start,
                    arrow_end,
                    inline_label: None,
                });
                i += tok.len();
                matched = true;
                break;
            }
        }
        if !matched {
            i += 1;
        }
    }

    ops
}

fn upsert_node(
    raw: &str,
    active_sg: Option<usize>,
    nodes: &mut Vec<FlowNode>,
    index: &mut HashMap<String, usize>,
) -> Result<usize, MermaidError> {
    // Strip optional `:::className` suffix.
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
    let shape = shape_opt.unwrap_or(NodeShape::Rect);
    nodes.push(FlowNode {
        label,
        shape,
        subgraph: active_sg,
    });
    index.insert(id, idx);
    Ok(idx)
}

fn parse_node_token(
    token: &str,
) -> Result<(String, Option<String>, Option<NodeShape>), MermaidError> {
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

    let pairs: &[(&str, &str, NodeShape)] = &[
        ("([", "])", NodeShape::Stadium),
        ("[(", ")]", NodeShape::Database),
        ("((", "))", NodeShape::Circle),
        ("[[", "]]", NodeShape::Subroutine),
        ("{{", "}}", NodeShape::Hexagon),
        ("[", "]", NodeShape::Rect),
        ("(", ")", NodeShape::Rounded),
        ("{", "}", NodeShape::Diamond),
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

fn layout_and_draw(
    direction: Direction,
    nodes: &[FlowNode],
    edges: &[FlowEdge],
    subgraphs: &[Subgraph],
) -> String {
    let n = nodes.len();
    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut indeg = vec![0usize; n];
    for e in edges {
        if e.from != e.to {
            adj[e.from].push(e.to);
            indeg[e.to] += 1;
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
    // Any nodes inside a cycle get placed sequentially after their predecessors.
    for i in 0..n {
        if !visited.contains(&i) {
            let max_pred = edges
                .iter()
                .filter(|e| e.to == i && e.from != i)
                .map(|e| rank[e.from])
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
    if matches!(direction, Direction::Bt | Direction::Rl) {
        layers.reverse();
    }

    // Compute natural box dimensions per node.
    let mut dims: Vec<(f64, f64)> = Vec::with_capacity(n);
    for node in nodes {
        let tw = estimate_text_width(&node.label, 13.0);
        let (w, h) = match node.shape {
            NodeShape::Diamond => ((tw + 52.0).max(96.0), 56.0),
            NodeShape::Circle => {
                let d = (tw + 30.0).max(56.0);
                (d, d)
            }
            NodeShape::Hexagon => ((tw + 44.0).max(108.0), 44.0),
            NodeShape::Database => ((tw + 36.0).max(112.0), 50.0),
            _ => ((tw + 32.0).max(104.0), 42.0),
        };
        dims.push((w, h));
    }

    let horizontal = matches!(direction, Direction::Lr | Direction::Rl);
    let pad = 32.0;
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

    let mut svg = SvgBuilder::new(
        canvas_w,
        canvas_h,
        format!(
            "Flowchart with {} nodes and {} edges",
            nodes.len(),
            edges.len()
        ),
    );

    // 1. Subgraph background containers
    for (sg_idx, sg) in subgraphs.iter().enumerate() {
        let members: Vec<BoxRect> = nodes
            .iter()
            .enumerate()
            .filter(|(_, node)| node.subgraph == Some(sg_idx))
            .map(|(i, _)| rects[i])
            .collect();
        if members.is_empty() {
            continue;
        }
        let min_x = members.iter().map(|r| r.x).fold(f64::INFINITY, f64::min) - 16.0;
        let min_y = members.iter().map(|r| r.y).fold(f64::INFINITY, f64::min) - 28.0;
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
        svg.rect(
            min_x.max(4.0),
            min_y.max(4.0),
            max_x - min_x.max(4.0),
            max_y - min_y.max(4.0),
            8.0,
            "md-subgraph",
        );
        svg.text(
            min_x.max(4.0) + 12.0,
            min_y.max(4.0) + 14.0,
            &sg.title,
            "start",
            "md-subgraph-title",
        );
    }

    // 2. Edges
    for e in edges {
        let a = rects[e.from];
        let b = rects[e.to];
        let edge_class = match e.style {
            EdgeStyle::Solid => "md-edge",
            EdgeStyle::Dotted => "md-edge md-edge-dashed",
            EdgeStyle::Thick => "md-edge md-edge-thick",
        };
        if e.from == e.to {
            // Self-loop on the right side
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
            if e.arrow_end {
                svg.arrowhead(cx, ey, ex, ey, 8.0, "md-arrow");
            }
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

        if e.arrow_end {
            let (tx, ty) = if !horizontal {
                (x2, mid_y)
            } else {
                (mid_x, y2)
            };
            svg.arrowhead(tx, ty, x2, y2, 8.0, "md-arrow");
        }
        if e.arrow_start {
            let (tx, ty) = if !horizontal {
                (x1, mid_y)
            } else {
                (mid_x, y1)
            };
            svg.arrowhead(tx, ty, x1, y1, 8.0, "md-arrow");
        }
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
            NodeShape::Rect => svg.rect(r.x, r.y, r.w, r.h, 5.0, "md-node"),
            NodeShape::Rounded => svg.rect(r.x, r.y, r.w, r.h, 12.0, "md-node"),
            NodeShape::Stadium => svg.rect(r.x, r.y, r.w, r.h, r.h / 2.0, "md-node"),
            NodeShape::Circle => svg.circle(cx, cy, r.w / 2.0, "md-node"),
            NodeShape::Diamond => {
                svg.polygon(
                    &[(cx, r.y), (r.x + r.w, cy), (cx, r.y + r.h), (r.x, cy)],
                    "md-node md-node-accent",
                );
            }
            NodeShape::Hexagon => {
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
            NodeShape::Subroutine => {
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
            NodeShape::Database => {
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
