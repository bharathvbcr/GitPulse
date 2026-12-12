//! Pure-Rust Mermaid Sequence Diagram (`sequenceDiagram`) parser and SVG layout.
//!
//! Renders top and bottom participant boxes, dashed vertical lifelines, crisp
//! horizontal message arrows (solid, dashed, cross, self-calls), notes, and
//! control blocks (`loop`, `alt`/`else`, `opt`, `par`).

use std::collections::HashMap;

use super::svg::{clean_label, estimate_text_width, fmt_num, SvgBuilder};
use super::{MermaidError, MAX_EDGES, MAX_NODES};

#[derive(Clone, Debug)]
struct Participant {
    label: String,
    is_actor: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ArrowKind {
    Solid,
    Dashed,
    SolidCross,
    DashedCross,
}

#[derive(Clone, Debug)]
enum Step {
    Message {
        from: usize,
        to: usize,
        label: String,
        kind: ArrowKind,
    },
    Note {
        from: usize,
        to: usize,
        text: String,
    },
    BlockStart {
        kind: String,
        label: String,
    },
    BlockDivider {
        label: String,
    },
    BlockEnd,
}

pub fn render(source: &str) -> Result<String, MermaidError> {
    let mut lines = source
        .lines()
        .map(strip_comment)
        .map(str::trim)
        .filter(|l| !l.is_empty());

    let header = lines
        .next()
        .ok_or_else(|| MermaidError::Parse("empty sequence diagram".into()))?;
    if !header.eq_ignore_ascii_case("sequenceDiagram") {
        return Err(MermaidError::Parse(format!(
            "expected `sequenceDiagram` header, found `{header}`"
        )));
    }

    let mut participants: Vec<Participant> = Vec::new();
    let mut p_index: HashMap<String, usize> = HashMap::new();
    let mut steps: Vec<Step> = Vec::new();
    let mut block_depth = 0usize;

    for line in lines {
        let lower = line.to_ascii_lowercase();
        if lower == "autonumber"
            || lower.starts_with("activate ")
            || lower.starts_with("deactivate ")
            || lower.starts_with("title ")
            || lower.starts_with("title:")
        {
            continue;
        }

        if let Some(rest) = strip_prefix_ci(line, "participant ") {
            add_participant(rest, false, &mut participants, &mut p_index)?;
            continue;
        }
        if let Some(rest) = strip_prefix_ci(line, "actor ") {
            add_participant(rest, true, &mut participants, &mut p_index)?;
            continue;
        }
        if let Some(rest) = strip_prefix_ci(line, "note ") {
            let step = parse_note(rest, &mut participants, &mut p_index)?;
            steps.push(step);
            continue;
        }
        for kw in ["loop", "alt", "opt", "par", "critical", "break", "rect"] {
            if lower == kw || lower.starts_with(&format!("{kw} ")) {
                let label = clean_label(line[kw.len()..].trim());
                steps.push(Step::BlockStart {
                    kind: kw.to_owned(),
                    label,
                });
                block_depth += 1;
                continue;
            }
        }
        if lower == "else"
            || lower.starts_with("else ")
            || lower == "and"
            || lower.starts_with("and ")
        {
            if block_depth == 0 {
                return Err(MermaidError::Parse(format!(
                    "unexpected `{line}` outside a sequence block"
                )));
            }
            let kw_len = if lower.starts_with("else") { 4 } else { 3 };
            steps.push(Step::BlockDivider {
                label: clean_label(line[kw_len..].trim()),
            });
            continue;
        }
        if lower == "end" {
            if block_depth == 0 {
                return Err(MermaidError::Parse(
                    "unexpected `end` without matching sequence block".into(),
                ));
            }
            block_depth -= 1;
            steps.push(Step::BlockEnd);
            continue;
        }

        // Message line: `From->>To: Label`
        let msg = parse_message(line, &mut participants, &mut p_index)?;
        if steps.len() >= MAX_EDGES {
            return Err(MermaidError::BudgetExceeded(format!(
                "sequence diagram exceeds maximum of {MAX_EDGES} steps"
            )));
        }
        steps.push(msg);
    }

    if block_depth > 0 {
        return Err(MermaidError::Parse(
            "unclosed block (`loop`/`alt`/`opt`) in sequence diagram".into(),
        ));
    }
    if participants.is_empty() {
        return Err(MermaidError::Parse(
            "sequence diagram contains no participants or messages".into(),
        ));
    }

    Ok(draw_sequence(&participants, &steps))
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

fn add_participant(
    rest: &str,
    is_actor: bool,
    participants: &mut Vec<Participant>,
    p_index: &mut HashMap<String, usize>,
) -> Result<usize, MermaidError> {
    let trimmed = rest.trim();
    let (id, label) = if let Some(pos) = trimmed.find(" as ") {
        (
            trimmed[..pos].trim().to_owned(),
            clean_label(trimmed[pos + 4..].trim()),
        )
    } else {
        let clean = clean_label(trimmed);
        (clean.clone(), clean)
    };
    if id.is_empty() {
        return Err(MermaidError::Parse("empty participant name".into()));
    }
    if let Some(&idx) = p_index.get(&id) {
        participants[idx].label = label;
        participants[idx].is_actor = is_actor;
        return Ok(idx);
    }
    if participants.len() >= MAX_NODES {
        return Err(MermaidError::BudgetExceeded(format!(
            "sequence diagram exceeds maximum of {MAX_NODES} participants"
        )));
    }
    let idx = participants.len();
    participants.push(Participant { label, is_actor });
    p_index.insert(id, idx);
    Ok(idx)
}

fn ensure_participant(
    raw: &str,
    participants: &mut Vec<Participant>,
    p_index: &mut HashMap<String, usize>,
) -> Result<usize, MermaidError> {
    let id = raw.trim().trim_end_matches(['+', '-']).trim().to_owned();
    if id.is_empty() {
        return Err(MermaidError::Parse("missing participant in message".into()));
    }
    if let Some(&idx) = p_index.get(&id) {
        return Ok(idx);
    }
    if participants.len() >= MAX_NODES {
        return Err(MermaidError::BudgetExceeded(format!(
            "sequence diagram exceeds maximum of {MAX_NODES} participants"
        )));
    }
    let idx = participants.len();
    participants.push(Participant {
        label: clean_label(&id),
        is_actor: false,
    });
    p_index.insert(id, idx);
    Ok(idx)
}

fn parse_note(
    rest: &str,
    participants: &mut Vec<Participant>,
    p_index: &mut HashMap<String, usize>,
) -> Result<Step, MermaidError> {
    let Some((target, text)) = rest.split_once(':') else {
        return Err(MermaidError::Parse(format!(
            "sequence note missing `:` in `Note {rest}`"
        )));
    };
    let target_trim = target.trim();
    let lower = target_trim.to_ascii_lowercase();
    let names = if lower.starts_with("over ") {
        target_trim[5..].trim()
    } else if lower.starts_with("left of ") {
        target_trim[8..].trim()
    } else if lower.starts_with("right of ") {
        target_trim[9..].trim()
    } else {
        return Err(MermaidError::Parse(format!(
            "invalid sequence note placement `{target_trim}`"
        )));
    };
    let (a, b) = if let Some((first, second)) = names.split_once(',') {
        (
            ensure_participant(first, participants, p_index)?,
            ensure_participant(second, participants, p_index)?,
        )
    } else {
        let p = ensure_participant(names, participants, p_index)?;
        (p, p)
    };
    Ok(Step::Note {
        from: a.min(b),
        to: a.max(b),
        text: clean_label(text),
    })
}

fn parse_message(
    line: &str,
    participants: &mut Vec<Participant>,
    p_index: &mut HashMap<String, usize>,
) -> Result<Step, MermaidError> {
    let (lhs, label) = match line.split_once(':') {
        Some((a, b)) => (a.trim(), clean_label(b)),
        None => (line.trim(), String::new()),
    };

    let operators: &[(&str, ArrowKind)] = &[
        ("-->>", ArrowKind::Dashed),
        ("->>", ArrowKind::Solid),
        ("--x", ArrowKind::DashedCross),
        ("-x", ArrowKind::SolidCross),
        ("--)", ArrowKind::Dashed),
        ("-)", ArrowKind::Solid),
        ("-->", ArrowKind::Dashed),
        ("->", ArrowKind::Solid),
    ];

    for &(op, kind) in operators {
        if let Some(pos) = lhs.find(op) {
            let from_raw = lhs[..pos].trim();
            let to_raw = lhs[pos + op.len()..].trim();
            let from = ensure_participant(from_raw, participants, p_index)?;
            let to = ensure_participant(to_raw, participants, p_index)?;
            return Ok(Step::Message {
                from,
                to,
                label,
                kind,
            });
        }
    }

    Err(MermaidError::Parse(format!(
        "unrecognized sequence diagram statement `{line}`"
    )))
}

fn draw_sequence(participants: &[Participant], steps: &[Step]) -> String {
    let n = participants.len();
    let pad_x = 36.0;
    let top_y = 20.0;
    let box_h = 40.0;
    let bottom_box_h = 34.0;
    let step_h = 52.0;

    // Width per participant box.
    let box_widths: Vec<f64> = participants
        .iter()
        .map(|p| (estimate_text_width(&p.label, 13.0) + 34.0).max(116.0))
        .collect();

    // Compute horizontal center for each participant, widening gaps for long message labels.
    let mut gaps = vec![68.0_f64; n.saturating_sub(1)];
    for step in steps {
        if let Step::Message {
            from, to, label, ..
        } = step
        {
            if from != to {
                let lo = (*from).min(*to);
                let hi = (*from).max(*to);
                let span_count = (hi - lo) as f64;
                let needed = (estimate_text_width(label, 11.5) + 44.0) / span_count;
                for gap in &mut gaps[lo..hi] {
                    if needed > *gap {
                        *gap = needed;
                    }
                }
            }
        }
    }

    let mut centers = vec![0.0_f64; n];
    let mut cursor = pad_x;
    for i in 0..n {
        let w = box_widths[i];
        centers[i] = cursor + w / 2.0;
        cursor += w;
        if i + 1 < n {
            let min_gap = (gaps[i] - (box_widths[i] + box_widths[i + 1]) / 2.0).max(40.0);
            cursor += min_gap;
        }
    }
    let total_w = (cursor + pad_x).max(320.0);

    // Count vertical rows.
    let mut y = top_y + box_h + 26.0;
    let mut row_ys: Vec<f64> = Vec::with_capacity(steps.len());
    for step in steps {
        row_ys.push(y);
        y += match step {
            Step::Message { from, to, .. } if from == to => step_h + 10.0,
            Step::Message { .. } => step_h,
            Step::Note { .. } => 44.0,
            Step::BlockStart { .. } => 28.0,
            Step::BlockDivider { .. } => 24.0,
            Step::BlockEnd => 14.0,
        };
    }

    let bottom_y = y + 12.0;
    let total_h = bottom_y + bottom_box_h + 20.0;

    let mut svg = SvgBuilder::new(
        total_w,
        total_h,
        format!("Sequence diagram with {} participants", participants.len()),
    );

    // 1. Control block frames (drawn behind lifelines/messages)
    let mut open_blocks: Vec<(usize, f64, String, String)> = Vec::new();
    for (idx, step) in steps.iter().enumerate() {
        match step {
            Step::BlockStart { kind, label } => {
                open_blocks.push((
                    open_blocks.len(),
                    row_ys[idx] - 12.0,
                    kind.clone(),
                    label.clone(),
                ));
            }
            Step::BlockEnd => {
                if let Some((depth, start_y, kind, label)) = open_blocks.pop() {
                    let inset = 14.0 + (depth as f64) * 8.0;
                    let frame_x = inset;
                    let frame_w = total_w - inset * 2.0;
                    let frame_h = (row_ys[idx] - start_y + 8.0).max(36.0);
                    svg.rect(frame_x, start_y, frame_w, frame_h, 6.0, "md-subgraph");
                    let badge = if label.is_empty() {
                        kind
                    } else {
                        format!("{kind} [{label}]")
                    };
                    svg.text(
                        frame_x + 10.0,
                        start_y + 13.0,
                        &badge,
                        "start",
                        "md-subgraph-title",
                    );
                }
            }
            _ => {}
        }
    }

    // 2. Lifelines
    for &cx in &centers {
        svg.line(cx, top_y + box_h, cx, bottom_y, "md-lifeline");
    }

    // 3. Top & Bottom Participant boxes
    for (i, p) in participants.iter().enumerate() {
        let w = box_widths[i];
        let x = centers[i] - w / 2.0;
        let top_class = if p.is_actor || i + 1 == n && n >= 3 {
            "md-node md-node-accent"
        } else {
            "md-node"
        };
        svg.rect(x, top_y, w, box_h, 5.0, top_class);
        svg.text(
            centers[i],
            top_y + box_h / 2.0,
            &p.label,
            "middle",
            "md-label",
        );

        svg.rect(x, bottom_y, w, bottom_box_h, 5.0, "md-node md-node-muted");
        svg.text(
            centers[i],
            bottom_y + bottom_box_h / 2.0,
            &p.label,
            "middle",
            "md-label md-label-muted",
        );
    }

    // 4. Messages, notes, block dividers
    for (idx, step) in steps.iter().enumerate() {
        let ry = row_ys[idx];
        match step {
            Step::Message {
                from,
                to,
                label,
                kind,
            } => {
                let x1 = centers[*from];
                let x2 = centers[*to];
                let dashed = matches!(kind, ArrowKind::Dashed | ArrowKind::DashedCross);
                let cross = matches!(kind, ArrowKind::SolidCross | ArrowKind::DashedCross);
                let edge_class = if dashed {
                    "md-edge md-edge-dashed"
                } else {
                    "md-edge"
                };

                if from == to {
                    let loop_w = 44.0;
                    let loop_h = 24.0;
                    let d = format!(
                        "M {} {} L {} {} L {} {} L {} {}",
                        fmt_num(x1 + 2.0),
                        fmt_num(ry),
                        fmt_num(x1 + loop_w),
                        fmt_num(ry),
                        fmt_num(x1 + loop_w),
                        fmt_num(ry + loop_h),
                        fmt_num(x1 + 4.0),
                        fmt_num(ry + loop_h),
                    );
                    svg.path(&d, edge_class);
                    svg.arrowhead(
                        x1 + loop_w,
                        ry + loop_h,
                        x1 + 4.0,
                        ry + loop_h,
                        8.0,
                        "md-arrow",
                    );
                    if !label.is_empty() {
                        svg.text(
                            x1 + loop_w + 8.0,
                            ry + loop_h / 2.0,
                            label,
                            "start",
                            "md-edge-label",
                        );
                    }
                } else {
                    let dir = if x2 > x1 { 1.0 } else { -1.0 };
                    let sx = x1 + dir * 4.0;
                    let ex = x2 - dir * 4.0;
                    if !label.is_empty() {
                        svg.text((x1 + x2) / 2.0, ry - 12.0, label, "middle", "md-edge-label");
                    }
                    svg.line(sx, ry, ex, ry, edge_class);
                    if cross {
                        let s = 5.0;
                        svg.line(ex - s, ry - s, ex + s, ry + s, "md-edge");
                        svg.line(ex - s, ry + s, ex + s, ry - s, "md-edge");
                    } else {
                        svg.arrowhead(sx, ry, ex, ry, 8.0, "md-arrow");
                    }
                }
            }
            Step::Note { from, to, text } => {
                let left = centers[*from] - 54.0;
                let right = centers[*to] + 54.0;
                let w = (right - left).max(estimate_text_width(text, 11.5) + 24.0);
                let cx = (centers[*from] + centers[*to]) / 2.0;
                svg.rect(cx - w / 2.0, ry - 14.0, w, 28.0, 4.0, "md-note-box");
                svg.text(cx, ry, text, "middle", "md-edge-label");
            }
            Step::BlockDivider { label } => {
                svg.line(22.0, ry, total_w - 22.0, ry, "md-lifeline");
                if !label.is_empty() {
                    svg.text(
                        30.0,
                        ry + 11.0,
                        &format!("[{label}]"),
                        "start",
                        "md-subgraph-title",
                    );
                }
            }
            Step::BlockStart { .. } | Step::BlockEnd => {}
        }
    }

    svg.finish()
}
