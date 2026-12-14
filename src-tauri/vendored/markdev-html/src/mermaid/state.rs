//! Pure-Rust Mermaid State Diagram (`stateDiagram` / `stateDiagram-v2`) parser and SVG layout.

use std::collections::{HashMap, HashSet, VecDeque};

use super::svg::{clean_label, estimate_text_width, fmt_num, SvgBuilder};
use super::{MermaidError, MAX_EDGES, MAX_NODES};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StateKind {
    Start,
    End,
    Normal,
}

#[derive(Clone, Debug)]
struct StateNode {
    label: String,
    kind: StateKind,
}

#[derive(Clone, Debug)]
struct Transition {
    from: usize,
    to: usize,
    label: String,
}

pub fn render(source: &str) -> Result<String, MermaidError> {
    let mut lines = source
        .lines()
        .map(strip_comment)
        .map(str::trim)
        .filter(|l| !l.is_empty());

    let header = lines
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
    let mut transitions: Vec<Transition> = Vec::new();
    let mut horizontal = false;
    let mut brace_depth = 0usize;

    for line in lines {
        let lower = line.to_ascii_lowercase();
        if lower.starts_with("direction ") {
            let dir = line[10..].trim().to_ascii_uppercase();
            horizontal = matches!(dir.as_str(), "LR" | "RL");
            continue;
        }
        if line == "}" {
            if brace_depth == 0 {
                return Err(MermaidError::Parse(
                    "unexpected `}` in state diagram".into(),
                ));
            }
            brace_depth -= 1;
            continue;
        }
        if lower.starts_with("note ") || lower == "end note" {
            continue;
        }

        // Composite state header: `state Name {`
        if let Some(rest) = strip_prefix_ci(line, "state ") {
            let trimmed = rest.trim();
            if let Some(before_brace) = trimmed.strip_suffix('{') {
                let (id, label) = parse_state_alias(before_brace)?;
                upsert_normal(&id, Some(label), &mut nodes, &mut index)?;
                brace_depth += 1;
                continue;
            }
            let (id, label) = parse_state_alias(trimmed)?;
            upsert_normal(&id, Some(label), &mut nodes, &mut index)?;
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
                ensure_pseudo("__start__", StateKind::Start, &mut nodes, &mut index)?
            } else {
                upsert_normal(from_raw, None, &mut nodes, &mut index)?
            };
            let to = if to_raw == "[*]" {
                ensure_pseudo("__end__", StateKind::End, &mut nodes, &mut index)?
            } else {
                upsert_normal(to_raw, None, &mut nodes, &mut index)?
            };
            if transitions.len() >= MAX_EDGES {
                return Err(MermaidError::BudgetExceeded(format!(
                    "state diagram exceeds maximum of {MAX_EDGES} transitions"
                )));
            }
            transitions.push(Transition { from, to, label });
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
            upsert_normal(id, Some(clean_label(desc)), &mut nodes, &mut index)?;
            continue;
        }

        return Err(MermaidError::Parse(format!(
            "unrecognized state diagram statement `{line}`"
        )));
    }

    if brace_depth > 0 {
        return Err(MermaidError::Parse("unclosed composite state `{`".into()));
    }
    if nodes.is_empty() {
        return Err(MermaidError::Parse(
            "state diagram contains no states or transitions".into(),
        ));
    }

    Ok(draw_state_diagram(&nodes, &transitions, horizontal))
}

fn strip_comment(line: &str) -> &str {
    match line.find("%%") {
        Some(pos) => &line[..pos],
        None => line,
    }
}

fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    if s.len() >= prefix.len() && s[..prefix.len()].eq_ignore_ascii_case(prefix) {
        Some(&s[prefix.len()..])
    } else {
        None
    }
}

fn parse_state_alias(raw: &str) -> Result<(String, String), MermaidError> {
    let trimmed = raw.trim();
    if let Some(pos) = trimmed.find(" as ") {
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
        label: String::new(),
        kind,
    });
    index.insert(key.to_owned(), idx);
    Ok(idx)
}

fn upsert_normal(
    raw_id: &str,
    label_opt: Option<String>,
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
        label,
        kind: StateKind::Normal,
    });
    index.insert(id, idx);
    Ok(idx)
}

fn draw_state_diagram(nodes: &[StateNode], transitions: &[Transition], horizontal: bool) -> String {
    let n = nodes.len();
    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut indeg = vec![0usize; n];
    for t in transitions {
        if t.from != t.to {
            adj[t.from].push(t.to);
            indeg[t.to] += 1;
        }
    }

    let mut rank = vec![0usize; n];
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
                rank[v] = (rank[u] + 1).min(n);
            }
            indeg[v] = indeg[v].saturating_sub(1);
            if indeg[v] == 0 {
                q.push_back(v);
            }
        }
    }
    for (i, slot) in rank.iter_mut().enumerate().take(n) {
        if !visited.contains(&i) {
            *slot = 1.min(n);
        }
    }
    // Keep End state on the last rank.
    let max_non_end = nodes
        .iter()
        .enumerate()
        .filter(|(_, node)| node.kind != StateKind::End)
        .map(|(i, _)| rank[i])
        .max()
        .unwrap_or(0);
    for (i, node) in nodes.iter().enumerate() {
        if node.kind == StateKind::End && rank[i] <= max_non_end {
            rank[i] = max_non_end + 1;
        }
    }

    let max_rank = rank.iter().copied().max().unwrap_or(0);
    let mut layers: Vec<Vec<usize>> = vec![Vec::new(); max_rank + 1];
    for (i, &r) in rank.iter().enumerate() {
        layers[r].push(i);
    }

    let dims: Vec<(f64, f64)> = nodes
        .iter()
        .map(|node| match node.kind {
            StateKind::Start => (22.0, 22.0),
            StateKind::End => (26.0, 26.0),
            StateKind::Normal => (
                (estimate_text_width(&node.label, 13.0) + 34.0).max(108.0),
                42.0,
            ),
        })
        .collect();

    let pad = 32.0;
    let gap_main = 62.0;
    let gap_cross = 40.0;
    let mut rects = vec![(0.0_f64, 0.0_f64, 0.0_f64, 0.0_f64); n];

    let (total_w, total_h) = if !horizontal {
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

    let mut svg = SvgBuilder::new(
        total_w,
        total_h,
        format!(
            "State diagram with {} states and {} transitions",
            nodes.len(),
            transitions.len()
        ),
    );

    // 1. Transitions
    for t in transitions {
        let (ax, ay, aw, ah) = rects[t.from];
        let (bx, by, bw, bh) = rects[t.to];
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

    // 2. State nodes
    for (i, node) in nodes.iter().enumerate() {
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
            StateKind::Normal => {
                svg.rect(x, y, w, h, 12.0, "md-node");
                svg.text(cx, cy, &node.label, "middle", "md-label");
            }
        }
    }

    svg.finish()
}
