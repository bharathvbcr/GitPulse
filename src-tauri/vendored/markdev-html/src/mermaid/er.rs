//! Pure-Rust Mermaid Entity-Relationship (`erDiagram`) IR parser and SVG layout.
//!
//! Renders entity cards with header dividers, highlighted PK/FK badges,
//! monospace field rows, `direction` support (`TD`/`TB`/`BT`/`LR`/`RL`), and
//! crow's-foot cardinality markers (`||`, `|o`, `o|`, `}|`, `|{`, `}o`, `o{`).

use std::collections::HashMap;

use super::frontend::{preprocess, strip_prefix_ci};
use super::ir::{ErAttribute, ErCardinality, ErDiagramIr, ErDirection, ErEntity, ErRelation};
use super::svg::{clean_label, estimate_text_width, SvgBuilder};
use super::{MermaidError, MAX_EDGES, MAX_NODES};

pub fn parse(source: &str) -> Result<ErDiagramIr, MermaidError> {
    let pre = preprocess(source)?;
    parse_lines(&pre.lines)
}

pub(crate) fn parse_lines(lines: &[String]) -> Result<ErDiagramIr, MermaidError> {
    let mut iter = lines.iter().map(String::as_str);
    let header = iter
        .next()
        .ok_or_else(|| MermaidError::Parse("empty ER diagram".into()))?;
    if !header.eq_ignore_ascii_case("erDiagram") {
        return Err(MermaidError::Parse(format!(
            "expected `erDiagram` header, found `{header}`"
        )));
    }

    let mut direction = ErDirection::Td;
    let mut entities: Vec<ErEntity> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    let mut relations: Vec<ErRelation> = Vec::new();
    let mut current_entity: Option<usize> = None;

    for line in iter {
        if let Some(ent_idx) = current_entity {
            if line == "}" {
                current_entity = None;
                continue;
            }
            let attr = parse_attribute(line)?;
            entities[ent_idx].attrs.push(attr);
            continue;
        }

        if let Some(dir_rest) = strip_prefix_ci(line, "direction ") {
            direction = parse_direction(dir_rest.trim())?;
            continue;
        }

        if let Some(before_brace) = line.strip_suffix('{') {
            let name = parse_entity_name(before_brace);
            if name.is_empty() {
                return Err(MermaidError::Parse("empty entity name before `{`".into()));
            }
            let idx = ensure_entity(&name, &mut entities, &mut index)?;
            current_entity = Some(idx);
            continue;
        }

        if line.contains("--") || line.contains("..") {
            let rel = parse_relation(line, &mut entities, &mut index)?;
            if relations.len() >= MAX_EDGES {
                return Err(MermaidError::BudgetExceeded(format!(
                    "ER diagram exceeds maximum of {MAX_EDGES} relationships"
                )));
            }
            relations.push(rel);
            continue;
        }

        // Bare entity declaration
        let name = parse_entity_name(line);
        if !name.is_empty() {
            ensure_entity(&name, &mut entities, &mut index)?;
        }
    }

    if current_entity.is_some() {
        return Err(MermaidError::Parse(
            "unclosed entity `{` block in ER diagram".into(),
        ));
    }
    if entities.is_empty() {
        return Err(MermaidError::Parse(
            "ER diagram contains no entities or relationships".into(),
        ));
    }

    Ok(ErDiagramIr {
        direction,
        entities,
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

fn parse_direction(raw: &str) -> Result<ErDirection, MermaidError> {
    match raw.trim_end_matches(';').to_ascii_uppercase().as_str() {
        "TD" | "TB" => Ok(ErDirection::Td),
        "BT" => Ok(ErDirection::Bt),
        "LR" => Ok(ErDirection::Lr),
        "RL" => Ok(ErDirection::Rl),
        other => Err(MermaidError::Parse(format!(
            "unknown ER diagram direction `{other}`"
        ))),
    }
}

fn parse_entity_name(raw: &str) -> String {
    let trimmed = raw.trim();
    // Handle optional display alias `ENTITY["Display"]` -> take display name or base.
    if let (Some(l), Some(r)) = (trimmed.find('['), trimmed.rfind(']')) {
        if r > l {
            let base = clean_label(&trimmed[..l]);
            if !base.is_empty() {
                return base;
            }
        }
    }
    clean_label(trimmed)
}

fn ensure_entity(
    name: &str,
    entities: &mut Vec<ErEntity>,
    index: &mut HashMap<String, usize>,
) -> Result<usize, MermaidError> {
    if let Some(&idx) = index.get(name) {
        return Ok(idx);
    }
    if entities.len() >= MAX_NODES {
        return Err(MermaidError::BudgetExceeded(format!(
            "ER diagram exceeds maximum of {MAX_NODES} entities"
        )));
    }
    let idx = entities.len();
    entities.push(ErEntity {
        name: name.to_owned(),
        attrs: Vec::new(),
    });
    index.insert(name.to_owned(), idx);
    Ok(idx)
}

fn parse_attribute(line: &str) -> Result<ErAttribute, MermaidError> {
    // Format: `type name [PK|FK|UK] ["comment"]`
    let before_comment = line.split('"').next().unwrap_or(line).trim();
    let parts: Vec<&str> = before_comment.split_whitespace().collect();
    if parts.len() < 2 {
        return Err(MermaidError::Parse(format!(
            "invalid ER attribute `{line}` (expected `type name`)"
        )));
    }
    let ty = clean_label(parts[0]);
    let name = clean_label(parts[1]);
    let key = if parts.len() >= 3 {
        clean_label(parts[2])
    } else {
        String::new()
    };
    Ok(ErAttribute { ty, name, key })
}

fn parse_relation(
    line: &str,
    entities: &mut Vec<ErEntity>,
    index: &mut HashMap<String, usize>,
) -> Result<ErRelation, MermaidError> {
    let (lhs, label) = match line.split_once(':') {
        Some((a, b)) => (a.trim(), clean_label(b)),
        None => (line.trim(), String::new()),
    };

    let (sep_pos, dashed) = if let Some(p) = lhs.find("--") {
        (p, false)
    } else if let Some(p) = lhs.find("..") {
        (p, true)
    } else {
        return Err(MermaidError::Parse(format!(
            "invalid ER relationship `{line}`"
        )));
    };

    let left_part = lhs[..sep_pos].trim();
    let right_part = lhs[sep_pos + 2..].trim();

    let (from_name, left_card) = split_left_cardinality(left_part)?;
    let (right_card, to_name) = split_right_cardinality(right_part)?;

    let from = ensure_entity(&clean_label(from_name), entities, index)?;
    let to = ensure_entity(&clean_label(to_name), entities, index)?;

    Ok(ErRelation {
        from,
        to,
        left: left_card,
        right: right_card,
        dashed,
        label,
    })
}

fn split_left_cardinality(s: &str) -> Result<(&str, ErCardinality), MermaidError> {
    let endings: &[(&str, ErCardinality)] = &[
        ("||", ErCardinality::ExactlyOne),
        ("|o", ErCardinality::ZeroOrOne),
        ("o|", ErCardinality::ZeroOrOne),
        ("}|", ErCardinality::OneOrMore),
        ("|{", ErCardinality::OneOrMore),
        ("}o", ErCardinality::ZeroOrMore),
        ("o{", ErCardinality::ZeroOrMore),
    ];
    for &(tok, card) in endings {
        if let Some(entity) = s.strip_suffix(tok) {
            let name = entity.trim();
            if !name.is_empty() {
                return Ok((name, card));
            }
        }
    }
    Err(MermaidError::Parse(format!(
        "unrecognized left cardinality in `{s}`"
    )))
}

fn split_right_cardinality(s: &str) -> Result<(ErCardinality, &str), MermaidError> {
    let starts: &[(&str, ErCardinality)] = &[
        ("||", ErCardinality::ExactlyOne),
        ("o|", ErCardinality::ZeroOrOne),
        ("|o", ErCardinality::ZeroOrOne),
        ("|{", ErCardinality::OneOrMore),
        ("}|", ErCardinality::OneOrMore),
        ("o{", ErCardinality::ZeroOrMore),
        ("}o", ErCardinality::ZeroOrMore),
    ];
    for &(tok, card) in starts {
        if let Some(entity) = s.strip_prefix(tok) {
            let name = entity.trim();
            if !name.is_empty() {
                return Ok((card, name));
            }
        }
    }
    Err(MermaidError::Parse(format!(
        "unrecognized right cardinality in `{s}`"
    )))
}

pub fn layout(ir: &ErDiagramIr) -> String {
    let entities = &ir.entities;
    let relations = &ir.relations;
    let n = entities.len();
    let header_h = 36.0;
    let row_h = 24.0;
    let pad = 32.0;
    let gap_x = 140.0;
    let gap_y = 64.0;

    let mut sizes: Vec<(f64, f64)> = Vec::with_capacity(n);
    for ent in entities {
        let mut w = estimate_text_width(&ent.name, 13.5) + 40.0;
        for a in &ent.attrs {
            let row_text = if a.key.is_empty() {
                format!("{}  {}", a.ty, a.name)
            } else {
                format!("{}  {}  {}", a.key, a.ty, a.name)
            };
            w = w.max(estimate_text_width(&row_text, 12.0) + 40.0);
        }
        w = w.max(176.0);
        let h = header_h + (ent.attrs.len().max(1) as f64) * row_h + 12.0;
        sizes.push((w, h));
    }

    let horizontal = matches!(ir.direction, ErDirection::Lr | ErDirection::Rl);
    let cols = if horizontal {
        n.clamp(1, 4)
    } else if n <= 2 {
        n.max(1)
    } else if n <= 6 {
        2
    } else {
        3
    };
    let rows = n.div_ceil(cols);

    let mut col_w = vec![0.0_f64; cols];
    let mut row_heights = vec![0.0_f64; rows];
    for (i, &(w, h)) in sizes.iter().enumerate() {
        let slot = match ir.direction {
            ErDirection::Rl | ErDirection::Bt => n - 1 - i,
            ErDirection::Td | ErDirection::Lr => i,
        };
        let c = slot % cols;
        let r = slot / cols;
        col_w[c] = col_w[c].max(w);
        row_heights[r] = row_heights[r].max(h);
    }

    let mut col_x = vec![0.0_f64; cols];
    let mut cx = pad;
    for c in 0..cols {
        col_x[c] = cx;
        cx += col_w[c] + gap_x;
    }
    let total_w = cx - gap_x + pad;

    let mut row_y = vec![0.0_f64; rows];
    let mut cy = pad;
    for r in 0..rows {
        row_y[r] = cy;
        cy += row_heights[r] + gap_y;
    }
    let total_h = cy - gap_y + pad;

    let mut pos: Vec<(f64, f64, f64, f64)> = Vec::with_capacity(n);
    for (i, &(w, h)) in sizes.iter().enumerate() {
        let slot = match ir.direction {
            ErDirection::Rl | ErDirection::Bt => n - 1 - i,
            ErDirection::Td | ErDirection::Lr => i,
        };
        let c = slot % cols;
        let r = slot / cols;
        let x = col_x[c] + (col_w[c] - w) / 2.0;
        let y = row_y[r] + (row_heights[r] - h) / 2.0;
        pos.push((x, y, w, h));
    }

    let mut svg = SvgBuilder::new(
        total_w,
        total_h,
        format!(
            "Entity Relationship diagram with {} entities and {} relationships",
            entities.len(),
            relations.len()
        ),
    );

    // 1. Relationships
    for rel in relations {
        let (ax, ay, aw, ah) = pos[rel.from];
        let (bx, by, bw, bh) = pos[rel.to];
        let acx = ax + aw / 2.0;
        let acy = ay + ah / 2.0;
        let bcx = bx + bw / 2.0;
        let bcy = by + bh / 2.0;

        let edge_class = if rel.dashed {
            "md-edge md-edge-accent md-edge-dashed"
        } else {
            "md-edge md-edge-accent"
        };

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

        svg.line(x1, y1, x2, y2, edge_class);
        draw_crows_foot(&mut svg, x1, y1, x2, y2, rel.left);
        draw_crows_foot(&mut svg, x2, y2, x1, y1, rel.right);

        if !rel.label.is_empty() {
            let mx = (x1 + x2) / 2.0;
            let my = (y1 + y2) / 2.0 - if same_row { 12.0 } else { 0.0 };
            if same_row {
                svg.text(mx, my, &rel.label, "middle", "md-edge-label");
            } else {
                svg.edge_label(mx, my, &rel.label);
            }
        }
    }

    // 2. Entity cards
    for (i, ent) in entities.iter().enumerate() {
        let (x, y, w, h) = pos[i];
        let card_class = if i % 2 == 1 {
            "md-node md-node-accent"
        } else {
            "md-node"
        };
        svg.rect(x, y, w, h, 5.0, card_class);
        svg.line(x, y + header_h, x + w, y + header_h, "md-node-divider");
        svg.text(
            x + w / 2.0,
            y + header_h / 2.0,
            &ent.name,
            "middle",
            "md-label md-label-bold",
        );

        for (ai, attr) in ent.attrs.iter().enumerate() {
            let ry = y + header_h + 16.0 + (ai as f64) * row_h;
            let mut tx = x + 14.0;
            if !attr.key.is_empty() {
                let key_class = if i % 2 == 1 {
                    "md-er-key md-er-key-accent"
                } else {
                    "md-er-key"
                };
                svg.text(tx, ry, &attr.key, "start", key_class);
                tx += estimate_text_width(&attr.key, 11.5) + 10.0;
            }
            svg.text(tx, ry, &attr.ty, "start", "md-er-type");
            tx += estimate_text_width(&attr.ty, 11.5) + 12.0;
            svg.text(tx, ry, &attr.name, "start", "md-er-name");
        }
    }

    svg.finish()
}

fn draw_crows_foot(svg: &mut SvgBuilder, x: f64, y: f64, ox: f64, oy: f64, card: ErCardinality) {
    let dx = ox - x;
    let dy = oy - y;
    let len = (dx * dx + dy * dy).sqrt();
    if len < 1.0 {
        return;
    }
    let ux = dx / len;
    let uy = dy / len;
    let px = -uy;
    let py = ux;

    let draw_bar = |svg: &mut SvgBuilder, dist: f64| {
        let cx = x + ux * dist;
        let cy = y + uy * dist;
        svg.line(
            cx - px * 8.0,
            cy - py * 8.0,
            cx + px * 8.0,
            cy + py * 8.0,
            "md-edge md-edge-accent",
        );
    };
    let draw_circle = |svg: &mut SvgBuilder, dist: f64| {
        svg.circle(x + ux * dist, y + uy * dist, 4.5, "md-er-circle");
    };
    let draw_fork = |svg: &mut SvgBuilder| {
        let base_x = x + ux * 13.0;
        let base_y = y + uy * 13.0;
        svg.line(
            base_x,
            base_y,
            x + px * 9.0,
            y + py * 9.0,
            "md-edge md-edge-accent",
        );
        svg.line(
            base_x,
            base_y,
            x - px * 9.0,
            y - py * 9.0,
            "md-edge md-edge-accent",
        );
    };

    match card {
        ErCardinality::ExactlyOne => {
            draw_bar(svg, 10.0);
            draw_bar(svg, 16.0);
        }
        ErCardinality::ZeroOrOne => {
            draw_bar(svg, 10.0);
            draw_circle(svg, 19.0);
        }
        ErCardinality::OneOrMore => {
            draw_fork(svg);
            draw_bar(svg, 16.0);
        }
        ErCardinality::ZeroOrMore => {
            draw_fork(svg);
            draw_circle(svg, 20.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direction_directive_sets_orientation_without_phantom_entity() {
        let src = "\
erDiagram
    direction LR
    CUSTOMER ||--o{ ORDER : places
    ORDER ||--|{ LINE_ITEM : contains
";
        let ir = parse(src).expect("ER direction LR should parse");
        assert_eq!(ir.direction, ErDirection::Lr);
        let names: Vec<&str> = ir.entities.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["CUSTOMER", "ORDER", "LINE_ITEM"]);
        let svg = layout(&ir);
        assert!(!svg.contains("direction LR"));
    }

    #[test]
    fn rejects_invalid_er_direction() {
        let src = "erDiagram\n  direction DIAGONAL\n  A ||--|| B : rel";
        assert!(matches!(parse(src), Err(MermaidError::Parse(_))));
    }
}
