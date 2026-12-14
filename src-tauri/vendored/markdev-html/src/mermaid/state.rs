//! Pure-Rust Mermaid State Diagram (`stateDiagram` / `stateDiagram-v2`) IR parser and SVG layout.
//!
//! Supports `direction` directives, state aliases (`state "Long" as s1`),
//! composite state containers (`state Active { ... }`) with scoped `[*]`
//! start/end pseudo-states and nested containers, and multiline labels.

use std::collections::{HashMap, HashSet, VecDeque};

use super::frontend::{preprocess, strip_prefix_ci};
use super::ir::{StateDiagramIr, StateKind, StateNode, StateTransition};
use super::svg::{clean_label, estimate_multiline_text_size, fmt_num, SvgBuilder};
use super::{MermaidError, MAX_EDGES, MAX_NODES};

pub fn parse(source: &str) -> Result<StateDiagramIr, MermaidError> {
    let pre = preprocess(source)?;
    parse_lines(&pre.lines)
}

pub(crate) fn parse_lines(lines: &[String]) -> Result<StateDiagramIr, MermaidError> {
    let mut iter = lines.iter().map(String::as_str);
    let header = iter
        .next()
        .ok_or_else(|| MermaidError::Parse("empty state diagram".into()))?;
    if !header.eq_ignore_ascii_case("stateDiagram")
        && !header.eq_ignore_ascii_case("stateDiagram-v2")
    {
        return Err(MermaidError::Parse(format!(
            "expected `stateDiagram` or `stateDiagram-v2` header, found `{header}`"
        )));
    }

    let mut nodes: Vec<StateNode> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    let mut transitions: Vec<StateTransition> = Vec::new();
    let mut horizontal = false;
    let mut composite_stack: Vec<usize> = Vec::new();
    let mut in_note_block = false;

    for line in iter {
        let lower = line.to_ascii_lowercase();
        if in_note_block {
            if lower == "end note" {
                in_note_block = false;
            }
            continue;
        }
        if lower.starts_with("note ") {
            if !line.contains(':') {
                in_note_block = true;
            }
            continue;
        }
        if lower == "end note" {
            continue;
        }
        if lower.starts_with("direction ") {
            let dir = line[10..].trim().to_ascii_uppercase();
            horizontal = matches!(dir.as_str(), "LR" | "RL");
            continue;
        }
        if line == "}" {
            if composite_stack.pop().is_none() {
                return Err(MermaidError::Parse(
                    "unexpected `}` in state diagram".into(),
                ));
            }
            continue;
        }
        if line == "--" {
            // Concurrent region separator inside a composite state.
            continue;
        }

        let active_parent = composite_stack.last().copied();

        // Composite state header: `state Name {` or `state "Label" as id {`
        if let Some(rest) = strip_prefix_ci(line, "state ") {
            let trimmed = rest.trim();
            if let Some(before_brace) = trimmed.strip_suffix('{') {
                let (id, label) = parse_state_alias(before_brace)?;
                let idx = upsert_state(
                    &id,
                    Some(label),
                    StateKind::Composite,
                    active_parent,
                    &mut nodes,
                    &mut index,
                )?;
                nodes[idx].kind = StateKind::Composite;
                composite_stack.push(idx);
                continue;
            }
            // Strip optional stereotype like `<<choice>>`, `<<fork>>`, `<<join>>`
            let cleaned_rest = trimmed.split("<<").next().unwrap_or(trimmed).trim();
            let (id, label) = parse_state_alias(cleaned_rest)?;
            upsert_state(
                &id,
                Some(label),
                StateKind::Normal,
                active_parent,
                &mut nodes,
                &mut index,
            )?;
            continue;
        }

        // Transition: `A --> B [: label]`
        if let Some(pos) = line.find("-->") {
            let from_raw = line[..pos].trim();
            let after = line[pos + 3..].trim();
            let (to_raw, label) = match after.split_once(':') {
                Some((t, l)) => (t.trim(), clean_label(l)),
                None => (after, String::new()),
            };
            if from_raw.is_empty() || to_raw.is_empty() {
                return Err(MermaidError::Parse(format!(
                    "incomplete transition `{line}`"
                )));
            }
            let from = if from_raw == "[*]" {
                let key = match active_parent {
                    Some(p) => format!("__start__@{p}"),
                    None => "__start__".into(),
                };
                ensure_pseudo(
                    &key,
                    StateKind::Start,
                    active_parent,
                    &mut nodes,
                    &mut index,
                )?
            } else {
                upsert_state(
                    from_raw,
                    None,
                    StateKind::Normal,
                    active_parent,
                    &mut nodes,
                    &mut index,
                )?
            };
            let to = if to_raw == "[*]" {
                let key = match active_parent {
                    Some(p) => format!("__end__@{p}"),
                    None => "__end__".into(),
                };
                ensure_pseudo(&key, StateKind::End, active_parent, &mut nodes, &mut index)?
            } else {
                upsert_state(
                    to_raw,
                    None,
                    StateKind::Normal,
                    active_parent,
                    &mut nodes,
                    &mut index,
                )?
            };
            if transitions.len() >= MAX_EDGES {
                return Err(MermaidError::BudgetExceeded(format!(
                    "state diagram exceeds maximum of {MAX_EDGES} transitions"
                )));
            }
            transitions.push(StateTransition { from, to, label });
            continue;
        }

        // State description: `s1 : Ready`
        if let Some((id_raw, desc)) = line.split_once(':') {
            let id = id_raw.trim();
            if id.is_empty() {
                return Err(MermaidError::Parse(format!(
                    "missing state id before `:` in `{line}`"
                )));
            }
            upsert_state(
                id,
                Some(clean_label(desc)),
                StateKind::Normal,
                active_parent,
                &mut nodes,
                &mut index,
            )?;
            continue;
        }

        return Err(MermaidError::Parse(format!(
            "unrecognized state diagram statement `{line}`"
        )));
    }

    if !composite_stack.is_empty() {
        return Err(MermaidError::Parse("unclosed composite state `{`".into()));
    }
    if nodes.is_empty() {
        return Err(MermaidError::Parse(
            "state diagram contains no states or transitions".into(),
        ));
    }

    Ok(StateDiagramIr {
        horizontal,
        nodes,
        transitions,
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

fn parse_state_alias(raw: &str) -> Result<(String, String), MermaidError> {
    let trimmed = raw.trim();
    if let Some(pos) = trimmed.to_ascii_lowercase().find(" as ") {
        let label = clean_label(trimmed[..pos].trim());
        let id = clean_label(trimmed[pos + 4..].trim());
        if id.is_empty() {
            return Err(MermaidError::Parse(format!(
                "missing state alias in `{raw}`"
            )));
        }
        Ok((
            id,
            if label.is_empty() {
                trimmed[pos + 4..].trim().to_owned()
            } else {
                label
            },
        ))
    } else {
        let name = clean_label(trimmed);
        if name.is_empty() {
            return Err(MermaidError::Parse("empty state name".into()));
        }
        Ok((name.clone(), name))
    }
}

fn ensure_pseudo(
    key: &str,
    kind: StateKind,
    parent: Option<usize>,
    nodes: &mut Vec<StateNode>,
    index: &mut HashMap<String, usize>,
) -> Result<usize, MermaidError> {
    if let Some(&idx) = index.get(key) {
        return Ok(idx);
    }
    if nodes.len() >= MAX_NODES {
        return Err(MermaidError::BudgetExceeded(format!(
            "state diagram exceeds maximum of {MAX_NODES} states"
        )));
    }
    let idx = nodes.len();
    nodes.push(StateNode {
        id: key.to_owned(),
        label: String::new(),
        kind,
        parent,
    });
    index.insert(key.to_owned(), idx);
    Ok(idx)
}

fn upsert_state(
    raw_id: &str,
    label_opt: Option<String>,
    kind: StateKind,
    parent: Option<usize>,
    nodes: &mut Vec<StateNode>,
    index: &mut HashMap<String, usize>,
) -> Result<usize, MermaidError> {
    let id = clean_label(raw_id);
    if id.is_empty() {
        return Err(MermaidError::Parse("empty state identifier".into()));
    }
    if let Some(&idx) = index.get(&id) {
        if let Some(lbl) = label_opt {
            if !lbl.is_empty() {
                nodes[idx].label = lbl;
            }
        }
        if nodes[idx].parent.is_none() && parent != Some(idx) {
            nodes[idx].parent = parent;
        }
        return Ok(idx);
    }
    if nodes.len() >= MAX_NODES {
        return Err(MermaidError::BudgetExceeded(format!(
            "state diagram exceeds maximum of {MAX_NODES} states"
        )));
    }
    let idx = nodes.len();
    let label = label_opt
        .filter(|l| !l.is_empty())
        .unwrap_or_else(|| id.clone());
    nodes.push(StateNode {
        id: id.clone(),
        label,
        kind,
        parent,
    });
    index.insert(id, idx);
    Ok(idx)
}

fn composite_descendants(comp_idx: usize, nodes: &[StateNode]) -> Vec<usize> {
    let mut allowed = HashSet::new();
    allowed.insert(comp_idx);
    let mut changed = true;
    while changed {
        changed = false;
        for (i, node) in nodes.iter().enumerate() {
            if let Some(p) = node.parent {
                if allowed.contains(&p) && allowed.insert(i) {
                    changed = true;
                }
            }
        }
    }
    nodes
        .iter()
        .enumerate()
        .filter(|(i, n)| {
            *i != comp_idx
                && n.kind != StateKind::Composite
                && n.parent.is_some_and(|p| allowed.contains(&p))
        })
        .map(|(i, _)| i)
        .collect()
}

fn state_depth(mut idx: usize, nodes: &[StateNode]) -> usize {
    let mut d = 0usize;
    while let Some(p) = nodes[idx].parent {
        d += 1;
        idx = p;
        if d > nodes.len() {
            break;
        }
    }
    d
}

pub fn layout(ir: &StateDiagramIr) -> String {
    let nodes = &ir.nodes;
    let transitions = &ir.transitions;
    let horizontal = ir.horizontal;
    let n = nodes.len();

    // Identify composite states that actually contain child states.
    let mut composite_children: HashMap<usize, Vec<usize>> = HashMap::new();
    for (i, node) in nodes.iter().enumerate() {
        if node.kind == StateKind::Composite {
            let desc = composite_descendants(i, nodes);
            if !desc.is_empty() {
                composite_children.insert(i, desc);
            }
        }
    }

    // Leaf nodes participate in layered ranking; non-empty composite states
    // wrap their children as containers.
    let leaf_indices: Vec<usize> = (0..n)
        .filter(|i| !composite_children.contains_key(i))
        .collect();
    let leaf_pos: HashMap<usize, usize> = leaf_indices
        .iter()
        .enumerate()
        .map(|(pos, &idx)| (idx, pos))
        .collect();
    let m = leaf_indices.len();

    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); m];
    let mut indeg = vec![0usize; m];
    for t in transitions {
        let from_leaves: Vec<usize> = if let Some(desc) = composite_children.get(&t.from) {
            desc.clone()
        } else {
            vec![t.from]
        };
        let to_leaves: Vec<usize> = if let Some(desc) = composite_children.get(&t.to) {
            desc.clone()
        } else {
            vec![t.to]
        };
        for &u in &from_leaves {
            for &v in &to_leaves {
                if u != v {
                    if let (Some(&lu), Some(&lv)) = (leaf_pos.get(&u), leaf_pos.get(&v)) {
                        adj[lu].push(lv);
                        indeg[lv] += 1;
                    }
                }
            }
        }
    }

    let mut rank = vec![0usize; m];
    let mut q = VecDeque::new();
    for (i, &d) in indeg.iter().enumerate() {
        if d == 0 {
            q.push_back(i);
        }
    }
    let mut visited = HashSet::new();
    while let Some(u) = q.pop_front() {
        visited.insert(u);
        for &v in &adj[u] {
            if rank[v] <= rank[u] {
                rank[v] = (rank[u] + 1).min(m);
            }
            indeg[v] = indeg[v].saturating_sub(1);
            if indeg[v] == 0 {
                q.push_back(v);
            }
        }
    }
    for (i, slot) in rank.iter_mut().enumerate().take(m) {
        if !visited.contains(&i) {
            *slot = 1.min(m);
        }
    }

    // Keep top-level End state on the last rank.
    let max_non_end = leaf_indices
        .iter()
        .enumerate()
        .filter(|(_, &orig)| !(nodes[orig].kind == StateKind::End && nodes[orig].parent.is_none()))
        .map(|(li, _)| rank[li])
        .max()
        .unwrap_or(0);
    for (li, &orig) in leaf_indices.iter().enumerate() {
        if nodes[orig].kind == StateKind::End
            && nodes[orig].parent.is_none()
            && rank[li] <= max_non_end
        {
            rank[li] = max_non_end + 1;
        }
    }

    let max_rank = rank.iter().copied().max().unwrap_or(0);
    let mut layers: Vec<Vec<usize>> = vec![Vec::new(); max_rank + 1];
    for (li, &r) in rank.iter().enumerate() {
        layers[r].push(leaf_indices[li]);
    }

    let dims: Vec<(f64, f64)> = nodes
        .iter()
        .map(|node| match node.kind {
            StateKind::Start => (22.0, 22.0),
            StateKind::End => (26.0, 26.0),
            StateKind::Normal | StateKind::Composite => {
                let (tw, th) = estimate_multiline_text_size(&node.label, 13.0, 17.0);
                ((tw + 34.0).max(108.0), (th + 22.0).max(42.0))
            }
        })
        .collect();

    let max_depth = (0..n).map(|i| state_depth(i, nodes)).max().unwrap_or(0);
    let pad = 32.0 + (max_depth as f64) * 16.0;
    let gap_main = 62.0;
    let gap_cross = 40.0;
    let mut rects = vec![(0.0_f64, 0.0_f64, 0.0_f64, 0.0_f64); n];

    let (mut total_w, mut total_h) = if !horizontal {
        let layer_w: Vec<f64> = layers
            .iter()
            .map(|l| {
                l.iter().map(|&i| dims[i].0).sum::<f64>()
                    + gap_cross * (l.len().saturating_sub(1) as f64)
            })
            .collect();
        let max_w = layer_w.iter().copied().fold(0.0_f64, f64::max);
        let tw = (max_w + pad * 2.0).max(260.0);
        let mut y = pad;
        for (li, layer) in layers.iter().enumerate() {
            let lh = layer.iter().map(|&i| dims[i].1).fold(24.0_f64, f64::max);
            let mut x = (tw - layer_w[li]) / 2.0;
            for &i in layer {
                let (w, h) = dims[i];
                rects[i] = (x, y + (lh - h) / 2.0, w, h);
                x += w + gap_cross;
            }
            y += lh + gap_main;
        }
        (tw, y - gap_main + pad)
    } else {
        let layer_h: Vec<f64> = layers
            .iter()
            .map(|l| {
                l.iter().map(|&i| dims[i].1).sum::<f64>()
                    + gap_cross * (l.len().saturating_sub(1) as f64)
            })
            .collect();
        let max_h = layer_h.iter().copied().fold(0.0_f64, f64::max);
        let th = (max_h + pad * 2.0).max(140.0);
        let mut x = pad;
        for (li, layer) in layers.iter().enumerate() {
            let lw = layer.iter().map(|&i| dims[i].0).fold(26.0_f64, f64::max);
            let mut y = (th - layer_h[li]) / 2.0;
            for &i in layer {
                let (w, h) = dims[i];
                rects[i] = (x + (lw - w) / 2.0, y, w, h);
                y += h + gap_cross;
            }
            x += lw + gap_main;
        }
        (x - gap_main + pad, th)
    };

    // Compute composite container bounding boxes bottom-up (innermost first).
    let mut comp_order: Vec<usize> = composite_children.keys().copied().collect();
    comp_order.sort_by_key(|&i| std::cmp::Reverse(state_depth(i, nodes)));
    for &ci in &comp_order {
        let child_rects: Vec<(f64, f64, f64, f64)> = nodes
            .iter()
            .enumerate()
            .filter(|(_, node)| node.parent == Some(ci))
            .map(|(idx, _)| rects[idx])
            .filter(|&(_, _, w, h)| w > 0.0 && h > 0.0)
            .collect();
        if child_rects.is_empty() {
            continue;
        }
        let min_x = (child_rects
            .iter()
            .map(|r| r.0)
            .fold(f64::INFINITY, f64::min)
            - 18.0)
            .max(4.0);
        let min_y = (child_rects
            .iter()
            .map(|r| r.1)
            .fold(f64::INFINITY, f64::min)
            - 30.0)
            .max(4.0);
        let max_x = child_rects
            .iter()
            .map(|r| r.0 + r.2)
            .fold(f64::NEG_INFINITY, f64::max)
            + 18.0;
        let max_y = child_rects
            .iter()
            .map(|r| r.1 + r.3)
            .fold(f64::NEG_INFINITY, f64::max)
            + 18.0;
        let w = (max_x - min_x).max(120.0);
        let h = (max_y - min_y).max(60.0);
        rects[ci] = (min_x, min_y, w, h);
        total_w = total_w.max(min_x + w + 12.0);
        total_h = total_h.max(min_y + h + 12.0);
    }

    let mut svg = SvgBuilder::new(
        total_w,
        total_h,
        format!(
            "State diagram with {} states and {} transitions",
            nodes.len(),
            transitions.len()
        ),
    );

    // 1. Composite state containers (outermost first)
    let mut draw_comps: Vec<usize> = composite_children.keys().copied().collect();
    draw_comps.sort_by_key(|&i| state_depth(i, nodes));
    for ci in draw_comps {
        let (x, y, w, h) = rects[ci];
        if w <= 0.0 || h <= 0.0 {
            continue;
        }
        svg.rect(x, y, w, h, 10.0, "md-subgraph");
        svg.text(
            x + 12.0,
            y + 15.0,
            &nodes[ci].label,
            "start",
            "md-subgraph-title",
        );
    }

    // 2. Transitions
    for t in transitions {
        let (ax, ay, aw, ah) = rects[t.from];
        let (bx, by, bw, bh) = rects[t.to];
        if aw <= 0.0 || bw <= 0.0 {
            continue;
        }
        let acx = ax + aw / 2.0;
        let acy = ay + ah / 2.0;
        let bcx = bx + bw / 2.0;
        let bcy = by + bh / 2.0;

        if t.from == t.to {
            let sx = ax + aw;
            let sy = ay + ah * 0.35;
            let ex = ax + aw;
            let ey = ay + ah * 0.7;
            let cx = sx + 28.0;
            let d = format!(
                "M {} {} C {} {}, {} {}, {} {}",
                fmt_num(sx),
                fmt_num(sy),
                fmt_num(cx),
                fmt_num(sy - 10.0),
                fmt_num(cx),
                fmt_num(ey + 10.0),
                fmt_num(ex),
                fmt_num(ey),
            );
            svg.path(&d, "md-edge");
            svg.arrowhead(cx, ey, ex, ey, 8.0, "md-arrow");
            if !t.label.is_empty() {
                svg.edge_label(cx + 12.0, (sy + ey) / 2.0, &t.label);
            }
            continue;
        }

        let (x1, y1, x2, y2) = if !horizontal {
            if bcy >= acy {
                (acx, ay + ah, bcx, by)
            } else {
                (acx, ay, bcx, by + bh)
            }
        } else if bcx >= acx {
            (ax + aw, acy, bx, bcy)
        } else {
            (ax, acy, bx + bw, bcy)
        };
        let mx = (x1 + x2) / 2.0;
        let my = (y1 + y2) / 2.0;

        let d = if !horizontal {
            format!(
                "M {} {} C {} {}, {} {}, {} {}",
                fmt_num(x1),
                fmt_num(y1),
                fmt_num(x1),
                fmt_num(my),
                fmt_num(x2),
                fmt_num(my),
                fmt_num(x2),
                fmt_num(y2),
            )
        } else {
            format!(
                "M {} {} C {} {}, {} {}, {} {}",
                fmt_num(x1),
                fmt_num(y1),
                fmt_num(mx),
                fmt_num(y1),
                fmt_num(mx),
                fmt_num(y2),
                fmt_num(x2),
                fmt_num(y2),
            )
        };
        svg.path(&d, "md-edge");
        let (tx, ty) = if !horizontal { (x2, my) } else { (mx, y2) };
        svg.arrowhead(tx, ty, x2, y2, 8.0, "md-arrow");
        if !t.label.is_empty() {
            svg.edge_label(mx, my, &t.label);
        }
    }

    // 3. Leaf state nodes
    for &i in &leaf_indices {
        let node = &nodes[i];
        let (x, y, w, h) = rects[i];
        let cx = x + w / 2.0;
        let cy = y + h / 2.0;
        match node.kind {
            StateKind::Start => {
                svg.circle(cx, cy, 9.0, "md-state-start");
            }
            StateKind::End => {
                svg.circle(cx, cy, 11.0, "md-state-end-outer");
                svg.circle(cx, cy, 6.0, "md-state-start");
            }
            StateKind::Normal | StateKind::Composite => {
                svg.rect(x, y, w, h, 12.0, "md-node");
                svg.text(cx, cy, &node.label, "middle", "md-label");
            }
        }
    }

    svg.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_renders_composite_state_container() {
        let src = "\
stateDiagram-v2
    [*] --> Active
    state Active {
        [*] --> Running
        Running --> Paused : pause
        Paused --> Running : resume
    }
    Active --> [*]
";
        let ir = parse(src).expect("composite state diagram should parse");
        let active_idx = ir
            .nodes
            .iter()
            .position(|n| n.id == "Active")
            .expect("Active state");
        assert_eq!(ir.nodes[active_idx].kind, StateKind::Composite);
        let running = ir
            .nodes
            .iter()
            .find(|n| n.id == "Running")
            .expect("Running state");
        assert_eq!(running.parent, Some(active_idx));

        let svg = layout(&ir);
        assert!(svg.contains("class=\"md-subgraph\""));
        assert!(svg.contains("class=\"md-subgraph-title\">Active</text>"));
        assert!(svg.contains(">Running</text>"));
        assert!(svg.contains(">Paused</text>"));
    }
}
