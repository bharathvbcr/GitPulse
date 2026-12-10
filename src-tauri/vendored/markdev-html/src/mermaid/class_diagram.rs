//! Pure-Rust Mermaid Class Diagram (`classDiagram`) parser and layered SVG layout.

use std::collections::{HashMap, HashSet, VecDeque};

use super::svg::{clean_label, estimate_text_width, fmt_num, SvgBuilder};
use super::{MermaidError, MAX_EDGES, MAX_NODES};

#[derive(Clone, Debug)]
struct ClassBox {
    name: String,
    annotation: Option<String>,
    fields: Vec<String>,
    methods: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RelKind {
    Inheritance,
    Realization,
    Composition,
    Aggregation,
    Association,
    Dependency,
    Link,
}

#[derive(Clone, Debug)]
struct ClassRel {
    from: usize,
    to: usize,
    kind: RelKind,
    dashed: bool,
    marker_on_from: bool,
    marker_on_to: bool,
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
        .ok_or_else(|| MermaidError::Parse("empty class diagram".into()))?;
    if !header.eq_ignore_ascii_case("classDiagram")
        && !header.eq_ignore_ascii_case("classDiagram-v2")
    {
        return Err(MermaidError::Parse(format!(
            "expected `classDiagram` header, found `{header}`"
        )));
    }

    let mut classes: Vec<ClassBox> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    let mut rels: Vec<ClassRel> = Vec::new();
    let mut current_class: Option<usize> = None;

    for line in lines {
        if let Some(cls_idx) = current_class {
            if line == "}" {
                current_class = None;
                continue;
            }
            if line.starts_with("<<") && line.ends_with(">>") {
                classes[cls_idx].annotation = Some(clean_label(line));
            } else {
                add_member(&mut classes[cls_idx], line);
            }
            continue;
        }

        let lower = line.to_ascii_lowercase();
        if lower.starts_with("direction ") || lower.starts_with("namespace ") || line == "}" {
            continue;
        }

        if let Some(rest) = strip_prefix_ci(line, "class ") {
            let trimmed = rest.trim();
            if let Some(before_brace) = trimmed.strip_suffix('{') {
                let name = parse_class_name(before_brace)?;
                let idx = ensure_class(&name, &mut classes, &mut index)?;
                current_class = Some(idx);
            } else {
                let name = parse_class_name(trimmed)?;
                ensure_class(&name, &mut classes, &mut index)?;
            }
            continue;
        }

        if let Some(rel) = try_parse_relation(line, &mut classes, &mut index)? {
            if rels.len() >= MAX_EDGES {
                return Err(MermaidError::BudgetExceeded(format!(
                    "class diagram exceeds maximum of {MAX_EDGES} relationships"
                )));
            }
            rels.push(rel);
            continue;
        }

        // `ClassName : +member` syntax
        if let Some((lhs, rhs)) = line.split_once(':') {
            let name = parse_class_name(lhs)?;
            let idx = ensure_class(&name, &mut classes, &mut index)?;
            let member = rhs.trim();
            if member.starts_with("<<") && member.ends_with(">>") {
                classes[idx].annotation = Some(clean_label(member));
            } else if !member.is_empty() {
                add_member(&mut classes[idx], member);
            }
            continue;
        }

        return Err(MermaidError::Parse(format!(
            "unrecognized class diagram statement `{line}`"
        )));
    }

    if current_class.is_some() {
        return Err(MermaidError::Parse("unclosed `class {` block".into()));
    }
    if classes.is_empty() {
        return Err(MermaidError::Parse(
            "class diagram contains no classes".into(),
        ));
    }

    Ok(draw_class_diagram(&classes, &rels))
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

fn parse_class_name(raw: &str) -> Result<String, MermaidError> {
    let trimmed = raw.trim();
    // Strip optional `["Display"]` or `~T~` generic decorations cleanly
    let base = trimmed.split_whitespace().next().unwrap_or("");
    let cleaned = clean_label(base);
    if cleaned.is_empty() {
        return Err(MermaidError::Parse(format!("invalid class name `{raw}`")));
    }
    Ok(cleaned)
}

fn ensure_class(
    name: &str,
    classes: &mut Vec<ClassBox>,
    index: &mut HashMap<String, usize>,
) -> Result<usize, MermaidError> {
    if let Some(&idx) = index.get(name) {
        return Ok(idx);
    }
    if classes.len() >= MAX_NODES {
        return Err(MermaidError::BudgetExceeded(format!(
            "class diagram exceeds maximum of {MAX_NODES} classes"
        )));
    }
    let idx = classes.len();
    classes.push(ClassBox {
        name: name.to_owned(),
        annotation: None,
        fields: Vec::new(),
        methods: Vec::new(),
    });
    index.insert(name.to_owned(), idx);
    Ok(idx)
}

fn add_member(cls: &mut ClassBox, raw: &str) {
    let cleaned = clean_label(raw);
    if cleaned.is_empty() {
        return;
    }
    if cleaned.contains('(') {
        cls.methods.push(cleaned);
    } else {
        cls.fields.push(cleaned);
    }
}

fn try_parse_relation(
    line: &str,
    classes: &mut Vec<ClassBox>,
    index: &mut HashMap<String, usize>,
) -> Result<Option<ClassRel>, MermaidError> {
    let (lhs, label) = match line.split_once(':') {
        Some((a, b)) => (a.trim(), clean_label(b)),
        None => (line.trim(), String::new()),
    };

    // Order longest operators first.
    let ops: &[(&str, RelKind, bool, bool, bool)] = &[
        ("<|--", RelKind::Inheritance, false, true, false),
        ("--|>", RelKind::Inheritance, false, false, true),
        ("<|..", RelKind::Realization, true, true, false),
        ("..|>", RelKind::Realization, true, false, true),
        ("*--", RelKind::Composition, false, true, false),
        ("--*", RelKind::Composition, false, false, true),
        ("o--", RelKind::Aggregation, false, true, false),
        ("--o", RelKind::Aggregation, false, false, true),
        ("-->", RelKind::Association, false, false, true),
        ("<--", RelKind::Association, false, true, false),
        ("..>", RelKind::Dependency, true, false, true),
        ("<..", RelKind::Dependency, true, true, false),
        ("--", RelKind::Link, false, false, false),
        ("..", RelKind::Link, true, false, false),
    ];

    for &(tok, kind, dashed, marker_on_from, marker_on_to) in ops {
        if let Some(pos) = lhs.find(tok) {
            let left_raw = strip_cardinality(lhs[..pos].trim());
            let right_raw = strip_cardinality(lhs[pos + tok.len()..].trim());
            if left_raw.is_empty() || right_raw.is_empty() {
                continue;
            }
            let from = ensure_class(&parse_class_name(left_raw)?, classes, index)?;
            let to = ensure_class(&parse_class_name(right_raw)?, classes, index)?;
            return Ok(Some(ClassRel {
                from,
                to,
                kind,
                dashed,
                marker_on_from,
                marker_on_to,
                label,
            }));
        }
    }
    Ok(None)
}

fn strip_cardinality(s: &str) -> &str {
    // Strip optional quoted cardinality like `"1"` or `"0..*"` at either end.
    let mut t = s.trim();
    if let Some(rest) = t.strip_prefix('"') {
        if let Some(end) = rest.find('"') {
            t = rest[end + 1..].trim();
        }
    }
    if let Some(pos) = t.rfind('"') {
        if t.ends_with('"') {
            if let Some(start) = t[..pos].rfind('"') {
                t = t[..start].trim();
            }
        }
    }
    t
}

fn draw_class_diagram(classes: &[ClassBox], rels: &[ClassRel]) -> String {
    let n = classes.len();
    let row_h = 20.0;
    let pad = 32.0;
    let gap_x = 56.0;
    let gap_y = 68.0;

    // Layer assignment (parent / supertype above subtype).
    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut indeg = vec![0usize; n];
    for r in rels {
        if r.from != r.to {
            adj[r.from].push(r.to);
            indeg[r.to] += 1;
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

    let max_rank = rank.iter().copied().max().unwrap_or(0);
    let mut layers: Vec<Vec<usize>> = vec![Vec::new(); max_rank + 1];
    for (i, &r) in rank.iter().enumerate() {
        layers[r].push(i);
    }

    // Compute box dimensions.
    let mut dims: Vec<(f64, f64, f64)> = Vec::with_capacity(n); // (w, h, header_h)
    for cls in classes {
        let mut w = estimate_text_width(&cls.name, 13.5) + 36.0;
        if let Some(ann) = &cls.annotation {
            w = w.max(estimate_text_width(ann, 11.0) + 36.0);
        }
        for m in cls.fields.iter().chain(cls.methods.iter()) {
            w = w.max(estimate_text_width(m, 11.5) + 32.0);
        }
        w = w.max(156.0);
        let header_h = if cls.annotation.is_some() { 48.0 } else { 34.0 };
        let fields_h = if cls.fields.is_empty() {
            0.0
        } else {
            (cls.fields.len() as f64) * row_h + 10.0
        };
        let methods_h = if cls.methods.is_empty() {
            0.0
        } else {
            (cls.methods.len() as f64) * row_h + 10.0
        };
        let h = header_h
            + fields_h
            + methods_h
            + if fields_h == 0.0 && methods_h == 0.0 {
                10.0
            } else {
                0.0
            };
        dims.push((w, h, header_h));
    }

    let layer_widths: Vec<f64> = layers
        .iter()
        .map(|layer| {
            let sum: f64 = layer.iter().map(|&i| dims[i].0).sum();
            sum + gap_x * (layer.len().saturating_sub(1) as f64)
        })
        .collect();
    let max_w = layer_widths.iter().copied().fold(0.0_f64, f64::max);
    let total_w = (max_w + pad * 2.0).max(320.0);

    let mut rects = vec![(0.0_f64, 0.0_f64, 0.0_f64, 0.0_f64); n];
    let mut y = pad;
    for (li, layer) in layers.iter().enumerate() {
        let lh = layer.iter().map(|&i| dims[i].1).fold(40.0_f64, f64::max);
        let mut x = (total_w - layer_widths[li]) / 2.0;
        for &i in layer {
            let (w, h, _) = dims[i];
            rects[i] = (x, y + (lh - h) / 2.0, w, h);
            x += w + gap_x;
        }
        y += lh + gap_y;
    }
    let total_h = (y - gap_y + pad).max(120.0);

    let mut svg = SvgBuilder::new(
        total_w,
        total_h,
        format!(
            "Class diagram with {} classes and {} relationships",
            classes.len(),
            rels.len()
        ),
    );

    // 1. Relationships
    for rel in rels {
        let (ax, ay, aw, ah) = rects[rel.from];
        let (bx, by, bw, bh) = rects[rel.to];
        let acx = ax + aw / 2.0;
        let acy = ay + ah / 2.0;
        let bcx = bx + bw / 2.0;
        let bcy = by + bh / 2.0;

        let same_row = (acy - bcy).abs() < 24.0;
        let (x1, y1, x2, y2) = if same_row {
            if bcx >= acx {
                (ax + aw, acy, bx, bcy)
            } else {
                (ax, acy, bx + bw, bcy)
            }
        } else if bcy >= acy {
            (acx, ay + ah, bcx, by)
        } else {
            (acx, ay, bcx, by + bh)
        };

        let edge_class = if rel.dashed {
            "md-edge md-edge-dashed"
        } else {
            "md-edge"
        };
        let mid_y = (y1 + y2) / 2.0;
        if same_row {
            svg.line(x1, y1, x2, y2, edge_class);
        } else {
            let d = format!(
                "M {} {} C {} {}, {} {}, {} {}",
                fmt_num(x1),
                fmt_num(y1),
                fmt_num(x1),
                fmt_num(mid_y),
                fmt_num(x2),
                fmt_num(mid_y),
                fmt_num(x2),
                fmt_num(y2),
            );
            svg.path(&d, edge_class);
        }

        if rel.marker_on_from {
            let (tx, ty) = if same_row { (x2, y2) } else { (x1, mid_y) };
            draw_uml_marker(&mut svg, tx, ty, x1, y1, rel.kind);
        }
        if rel.marker_on_to {
            let (tx, ty) = if same_row { (x1, y1) } else { (x2, mid_y) };
            draw_uml_marker(&mut svg, tx, ty, x2, y2, rel.kind);
        }
        if !rel.label.is_empty() {
            svg.edge_label((x1 + x2) / 2.0, mid_y, &rel.label);
        }
    }

    // 2. Class boxes
    for (i, cls) in classes.iter().enumerate() {
        let (x, y, w, h) = rects[i];
        let header_h = dims[i].2;
        svg.rect(x, y, w, h, 5.0, "md-node");
        if let Some(ann) = &cls.annotation {
            svg.text(x + w / 2.0, y + 14.0, ann, "middle", "md-er-key");
            svg.text(
                x + w / 2.0,
                y + 33.0,
                &cls.name,
                "middle",
                "md-label md-label-bold",
            );
        } else {
            svg.text(
                x + w / 2.0,
                y + header_h / 2.0,
                &cls.name,
                "middle",
                "md-label md-label-bold",
            );
        }

        let mut cur_y = y + header_h;
        if !cls.fields.is_empty() {
            svg.line(x, cur_y, x + w, cur_y, "md-node-divider");
            cur_y += 14.0;
            for f in &cls.fields {
                svg.text(x + 12.0, cur_y, f, "start", "md-er-name");
                cur_y += row_h;
            }
            cur_y -= 4.0;
        }
        if !cls.methods.is_empty() {
            svg.line(x, cur_y, x + w, cur_y, "md-node-divider");
            cur_y += 14.0;
            for m in &cls.methods {
                svg.text(x + 12.0, cur_y, m, "start", "md-er-name");
                cur_y += row_h;
            }
        }
    }

    svg.finish()
}

fn draw_uml_marker(svg: &mut SvgBuilder, x1: f64, y1: f64, x2: f64, y2: f64, kind: RelKind) {
    match kind {
        RelKind::Inheritance | RelKind::Realization => {
            svg.hollow_triangle(x1, y1, x2, y2, 11.0, "md-uml-hollow");
        }
        RelKind::Composition => {
            svg.diamond_marker(x1, y1, x2, y2, 10.0, "md-arrow");
        }
        RelKind::Aggregation => {
            svg.diamond_marker(x1, y1, x2, y2, 10.0, "md-uml-hollow");
        }
        RelKind::Association | RelKind::Dependency => {
            svg.arrowhead(x1, y1, x2, y2, 8.5, "md-arrow");
        }
        RelKind::Link => {}
    }
}
