//! Pure-Rust Mermaid Class Diagram (`classDiagram`) IR parser and layered SVG layout.
//!
//! Supports UML relationships (inheritance, realization, composition,
//! aggregation, association, dependency, links), generic type parameters
//! (`List~String~`, `Map~K, V~`), quoted endpoint cardinalities (`"1"`, `"0..*"`),
//! stereotypes (`<<interface>>`), and `direction` directives.

use std::collections::{HashMap, HashSet, VecDeque};

use super::frontend::{preprocess, strip_prefix_ci};
use super::ir::{ClassDef, ClassDiagramIr, ClassDirection, ClassRelKind, ClassRelation};
use super::svg::{clean_label, estimate_text_width, fmt_num, SvgBuilder};
use super::{MermaidError, MAX_EDGES, MAX_NODES};

pub fn parse(source: &str) -> Result<ClassDiagramIr, MermaidError> {
    let pre = preprocess(source)?;
    parse_lines(&pre.lines)
}

pub(crate) fn parse_lines(lines: &[String]) -> Result<ClassDiagramIr, MermaidError> {
    let mut iter = lines.iter().map(String::as_str);
    let header = iter
        .next()
        .ok_or_else(|| MermaidError::Parse("empty class diagram".into()))?;
    if !header.eq_ignore_ascii_case("classDiagram")
        && !header.eq_ignore_ascii_case("classDiagram-v2")
    {
        return Err(MermaidError::Parse(format!(
            "expected `classDiagram` header, found `{header}`"
        )));
    }

    let mut direction = ClassDirection::Td;
    let mut classes: Vec<ClassDef> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    let mut relations: Vec<ClassRelation> = Vec::new();
    let mut current_class: Option<usize> = None;

    for line in iter {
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
        if let Some(dir_rest) = strip_prefix_ci(line, "direction ") {
            direction = match dir_rest
                .trim()
                .trim_end_matches(';')
                .to_ascii_uppercase()
                .as_str()
            {
                "TD" | "TB" => ClassDirection::Td,
                "BT" => ClassDirection::Bt,
                "LR" => ClassDirection::Lr,
                "RL" => ClassDirection::Rl,
                _ => ClassDirection::Td,
            };
            continue;
        }
        if lower.starts_with("namespace ")
            || lower.starts_with("note ")
            || lower.starts_with("style ")
            || lower.starts_with("classdef ")
            || line == "}"
        {
            continue;
        }

        if let Some(rest) = strip_prefix_ci(line, "class ") {
            let trimmed = rest.trim();
            if let Some(before_brace) = trimmed.strip_suffix('{') {
                let (id, name, generics) = parse_class_ident(before_brace)?;
                let idx = ensure_class(&id, &name, generics, &mut classes, &mut index)?;
                current_class = Some(idx);
            } else {
                let (id, name, generics) = parse_class_ident(trimmed)?;
                ensure_class(&id, &name, generics, &mut classes, &mut index)?;
            }
            continue;
        }

        if let Some(rel) = try_parse_relation(line, &mut classes, &mut index)? {
            if relations.len() >= MAX_EDGES {
                return Err(MermaidError::BudgetExceeded(format!(
                    "class diagram exceeds maximum of {MAX_EDGES} relationships"
                )));
            }
            relations.push(rel);
            continue;
        }

        // `ClassName : +member` syntax
        if let Some((lhs, rhs)) = line.split_once(':') {
            let (id, name, generics) = parse_class_ident(lhs)?;
            let idx = ensure_class(&id, &name, generics, &mut classes, &mut index)?;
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

    Ok(ClassDiagramIr {
        direction,
        classes,
        relations,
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

/// Parses `Name`, `Name~T~`, `Name~K, V~`, or `Name["Display"]` into
/// `(lookup_id, display_base_name, Option<generics>)`.
fn parse_class_ident(raw: &str) -> Result<(String, String, Option<String>), MermaidError> {
    let trimmed = raw.trim();
    // Strip optional `["Display"]` alias
    let (core, alias) = if let (Some(l), Some(r)) = (trimmed.find('['), trimmed.rfind(']')) {
        if r > l {
            (trimmed[..l].trim(), Some(clean_label(&trimmed[l + 1..r])))
        } else {
            (trimmed, None)
        }
    } else {
        (trimmed, None)
    };

    // Extract generic type parameters `Base~T~` or `Base~K, V~`
    if let (Some(t1), Some(t2)) = (core.find('~'), core.rfind('~')) {
        if t2 > t1 {
            let base = clean_label(core[..t1].trim());
            let gen = clean_label(core[t1 + 1..t2].trim());
            if !base.is_empty() {
                let display = alias
                    .filter(|a| !a.is_empty())
                    .unwrap_or_else(|| base.clone());
                let gen_opt = if gen.is_empty() { None } else { Some(gen) };
                return Ok((base, display, gen_opt));
            }
        }
    }

    let base = core.split_whitespace().next().unwrap_or("");
    let cleaned = clean_label(base);
    if cleaned.is_empty() {
        return Err(MermaidError::Parse(format!("invalid class name `{raw}`")));
    }
    let display = alias
        .filter(|a| !a.is_empty())
        .unwrap_or_else(|| cleaned.clone());
    Ok((cleaned, display, None))
}

fn ensure_class(
    id: &str,
    name: &str,
    generics: Option<String>,
    classes: &mut Vec<ClassDef>,
    index: &mut HashMap<String, usize>,
) -> Result<usize, MermaidError> {
    if let Some(&idx) = index.get(id) {
        if classes[idx].generics.is_none() && generics.is_some() {
            classes[idx].generics = generics;
        }
        return Ok(idx);
    }
    if classes.len() >= MAX_NODES {
        return Err(MermaidError::BudgetExceeded(format!(
            "class diagram exceeds maximum of {MAX_NODES} classes"
        )));
    }
    let idx = classes.len();
    classes.push(ClassDef {
        id: id.to_owned(),
        name: name.to_owned(),
        generics,
        annotation: None,
        fields: Vec::new(),
        methods: Vec::new(),
    });
    index.insert(id.to_owned(), idx);
    Ok(idx)
}

fn add_member(cls: &mut ClassDef, raw: &str) {
    let cleaned = clean_label(raw).replace('~', "<>");
    // Convert `List~T~` in member signatures to `List<T>` cleanly.
    let formatted = format_member_generics(&clean_label(raw));
    let _ = cleaned;
    if formatted.is_empty() {
        return;
    }
    if formatted.contains('(') {
        cls.methods.push(formatted);
    } else {
        cls.fields.push(formatted);
    }
}

fn format_member_generics(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut open = false;
    for ch in s.chars() {
        if ch == '~' {
            out.push(if open { '>' } else { '<' });
            open = !open;
        } else {
            out.push(ch);
        }
    }
    out
}

fn try_parse_relation(
    line: &str,
    classes: &mut Vec<ClassDef>,
    index: &mut HashMap<String, usize>,
) -> Result<Option<ClassRelation>, MermaidError> {
    let (lhs, label) = match line.split_once(':') {
        Some((a, b)) => (a.trim(), clean_label(b)),
        None => (line.trim(), String::new()),
    };

    let ops: &[(&str, ClassRelKind, bool, bool, bool)] = &[
        ("<|--", ClassRelKind::Inheritance, false, true, false),
        ("--|>", ClassRelKind::Inheritance, false, false, true),
        ("<|..", ClassRelKind::Realization, true, true, false),
        ("..|>", ClassRelKind::Realization, true, false, true),
        ("*--", ClassRelKind::Composition, false, true, false),
        ("--*", ClassRelKind::Composition, false, false, true),
        ("o--", ClassRelKind::Aggregation, false, true, false),
        ("--o", ClassRelKind::Aggregation, false, false, true),
        ("-->", ClassRelKind::Association, false, false, true),
        ("<--", ClassRelKind::Association, false, true, false),
        ("..>", ClassRelKind::Dependency, true, false, true),
        ("<..", ClassRelKind::Dependency, true, true, false),
        ("--", ClassRelKind::Link, false, false, false),
        ("..", ClassRelKind::Link, true, false, false),
    ];

    for &(tok, kind, dashed, marker_on_from, marker_on_to) in ops {
        if let Some(pos) = lhs.find(tok) {
            let (left_raw, from_cardinality) = extract_trailing_cardinality(lhs[..pos].trim());
            let (to_cardinality, right_raw) =
                extract_leading_cardinality(lhs[pos + tok.len()..].trim());
            if left_raw.is_empty() || right_raw.is_empty() {
                continue;
            }
            let (from_id, from_name, from_gen) = parse_class_ident(left_raw)?;
            let (to_id, to_name, to_gen) = parse_class_ident(right_raw)?;
            let from = ensure_class(&from_id, &from_name, from_gen, classes, index)?;
            let to = ensure_class(&to_id, &to_name, to_gen, classes, index)?;
            return Ok(Some(ClassRelation {
                from,
                to,
                kind,
                dashed,
                marker_on_from,
                marker_on_to,
                from_cardinality,
                to_cardinality,
                label,
            }));
        }
    }
    Ok(None)
}

/// Extracts optional trailing quoted cardinality from the left side of an
/// operator, e.g. `Customer "1"` -> `("Customer", Some("1"))`.
fn extract_trailing_cardinality(s: &str) -> (&str, Option<String>) {
    let t = s.trim();
    if let Some(without_end) = t.strip_suffix('"') {
        if let Some(open) = without_end.rfind('"') {
            let class_part = without_end[..open].trim();
            let card = clean_label(&without_end[open + 1..]);
            if !class_part.is_empty() {
                return (class_part, if card.is_empty() { None } else { Some(card) });
            }
        }
    }
    (t, None)
}

/// Extracts optional leading quoted cardinality from the right side of an
/// operator, e.g. `"0..*" Order` -> `(Some("0..*"), "Order")`.
fn extract_leading_cardinality(s: &str) -> (Option<String>, &str) {
    let t = s.trim();
    if let Some(after_open) = t.strip_prefix('"') {
        if let Some(close) = after_open.find('"') {
            let card = clean_label(&after_open[..close]);
            let class_part = after_open[close + 1..].trim();
            if !class_part.is_empty() {
                return (if card.is_empty() { None } else { Some(card) }, class_part);
            }
        }
    }
    (None, t)
}

pub fn layout(ir: &ClassDiagramIr) -> String {
    let classes = &ir.classes;
    let rels = &ir.relations;
    let n = classes.len();
    let row_h = 20.0;
    let pad = 32.0;
    let gap_x = 56.0;
    let gap_y = 68.0;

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
    if matches!(ir.direction, ClassDirection::Bt | ClassDirection::Rl) {
        layers.reverse();
    }

    let display_names: Vec<String> = classes.iter().map(ClassDef::display_name).collect();
    let mut dims: Vec<(f64, f64, f64)> = Vec::with_capacity(n);
    for (idx, cls) in classes.iter().enumerate() {
        let mut w = estimate_text_width(&display_names[idx], 13.5) + 36.0;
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

    let horizontal = matches!(ir.direction, ClassDirection::Lr | ClassDirection::Rl);
    let mut rects = vec![(0.0_f64, 0.0_f64, 0.0_f64, 0.0_f64); n];

    let (total_w, total_h) = if !horizontal {
        let layer_widths: Vec<f64> = layers
            .iter()
            .map(|layer| {
                let sum: f64 = layer.iter().map(|&i| dims[i].0).sum();
                sum + gap_x * (layer.len().saturating_sub(1) as f64)
            })
            .collect();
        let max_w = layer_widths.iter().copied().fold(0.0_f64, f64::max);
        let tw = (max_w + pad * 2.0).max(320.0);
        let mut y = pad;
        for (li, layer) in layers.iter().enumerate() {
            let lh = layer.iter().map(|&i| dims[i].1).fold(40.0_f64, f64::max);
            let mut x = (tw - layer_widths[li]) / 2.0;
            for &i in layer {
                let (w, h, _) = dims[i];
                rects[i] = (x, y + (lh - h) / 2.0, w, h);
                x += w + gap_x;
            }
            y += lh + gap_y;
        }
        (tw, (y - gap_y + pad).max(120.0))
    } else {
        let layer_heights: Vec<f64> = layers
            .iter()
            .map(|layer| {
                let sum: f64 = layer.iter().map(|&i| dims[i].1).sum();
                sum + gap_y * (layer.len().saturating_sub(1) as f64)
            })
            .collect();
        let max_h = layer_heights.iter().copied().fold(0.0_f64, f64::max);
        let th = (max_h + pad * 2.0).max(160.0);
        let mut x = pad;
        for (li, layer) in layers.iter().enumerate() {
            let lw = layer.iter().map(|&i| dims[i].0).fold(156.0_f64, f64::max);
            let mut y = (th - layer_heights[li]) / 2.0;
            for &i in layer {
                let (w, h, _) = dims[i];
                rects[i] = (x + (lw - w) / 2.0, y, w, h);
                y += h + gap_y;
            }
            x += lw + gap_x + 24.0;
        }
        ((x - gap_x - 24.0 + pad).max(320.0), th)
    };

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
        if let Some(card) = &rel.from_cardinality {
            let (cx, cy) = endpoint_cardinality_pos(x1, y1, x2, y2, same_row);
            svg.text(cx, cy, card, "middle", "md-edge-label");
        }
        if let Some(card) = &rel.to_cardinality {
            let (cx, cy) = endpoint_cardinality_pos(x2, y2, x1, y1, same_row);
            svg.text(cx, cy, card, "middle", "md-edge-label");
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
                &display_names[i],
                "middle",
                "md-label md-label-bold",
            );
        } else {
            svg.text(
                x + w / 2.0,
                y + header_h / 2.0,
                &display_names[i],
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

fn endpoint_cardinality_pos(x: f64, y: f64, ox: f64, oy: f64, same_row: bool) -> (f64, f64) {
    if same_row {
        let dir = if ox >= x { 1.0 } else { -1.0 };
        (x + dir * 18.0, y - 12.0)
    } else {
        let dir = if oy >= y { 1.0 } else { -1.0 };
        (x + 16.0, y + dir * 16.0)
    }
}

fn draw_uml_marker(svg: &mut SvgBuilder, x1: f64, y1: f64, x2: f64, y2: f64, kind: ClassRelKind) {
    match kind {
        ClassRelKind::Inheritance | ClassRelKind::Realization => {
            svg.hollow_triangle(x1, y1, x2, y2, 11.0, "md-uml-hollow");
        }
        ClassRelKind::Composition => {
            svg.diamond_marker(x1, y1, x2, y2, 10.0, "md-arrow");
        }
        ClassRelKind::Aggregation => {
            svg.diamond_marker(x1, y1, x2, y2, 10.0, "md-uml-hollow");
        }
        ClassRelKind::Association | ClassRelKind::Dependency => {
            svg.arrowhead(x1, y1, x2, y2, 8.5, "md-arrow");
        }
        ClassRelKind::Link => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_generics_and_relationship_cardinality() {
        let src = "\
classDiagram
    class Repository~T~ {
        +List~T~ items
        +find(id) T
    }
    class Customer
    Repository~T~ \"1\" --> \"0..*\" Customer : tracks
";
        let ir = parse(src).expect("class generics and cardinality must parse");
        assert_eq!(ir.classes.len(), 2);
        assert_eq!(ir.classes[0].id, "Repository");
        assert_eq!(ir.classes[0].generics.as_deref(), Some("T"));
        assert_eq!(ir.classes[0].display_name(), "Repository<T>");
        assert_eq!(ir.classes[0].fields[0], "+List<T> items");
        assert_eq!(ir.relations.len(), 1);
        assert_eq!(ir.relations[0].from_cardinality.as_deref(), Some("1"));
        assert_eq!(ir.relations[0].to_cardinality.as_deref(), Some("0..*"));

        let svg = layout(&ir);
        assert!(svg.contains("Repository&lt;T&gt;"));
        assert!(svg.contains(">1</text>"));
        assert!(svg.contains(">0..*</text>"));
    }
}
