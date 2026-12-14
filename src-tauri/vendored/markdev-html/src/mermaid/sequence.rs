//! Pure-Rust Mermaid Sequence Diagram (`sequenceDiagram`) IR parser and SVG layout.
//!
//! Renders top and bottom participant boxes, dashed vertical lifelines, crisp
//! horizontal message arrows (solid, dashed, cross, self-calls), notes,
//! activation shorthands (`->>+`, `-->>-`), and nested control blocks
//! (`loop`, `alt`/`else`, `opt`, `par`/`and`, `critical`/`option`, `break`, `rect`).

use std::collections::HashMap;

use super::frontend::{preprocess, strip_prefix_ci};
use super::ir::{SequenceArrowKind, SequenceIr, SequenceParticipant, SequenceStep};
use super::svg::{
    clean_label, estimate_multiline_text_size, estimate_text_width, fmt_num, SvgBuilder,
};
use super::{MermaidError, MAX_EDGES, MAX_NODES};

pub fn parse(source: &str) -> Result<SequenceIr, MermaidError> {
    let pre = preprocess(source)?;
    parse_lines(&pre.lines)
}

pub(crate) fn parse_lines(lines: &[String]) -> Result<SequenceIr, MermaidError> {
    let mut iter = lines.iter().map(String::as_str);
    let header = iter
        .next()
        .ok_or_else(|| MermaidError::Parse("empty sequence diagram".into()))?;
    if !header.eq_ignore_ascii_case("sequenceDiagram") {
        return Err(MermaidError::Parse(format!(
            "expected `sequenceDiagram` header, found `{header}`"
        )));
    }

    let mut participants: Vec<SequenceParticipant> = Vec::new();
    let mut p_index: HashMap<String, usize> = HashMap::new();
    let mut steps: Vec<SequenceStep> = Vec::new();
    let mut block_depth = 0usize;

    'lines: for line in iter {
        let lower = line.to_ascii_lowercase();
        if lower == "autonumber"
            || lower.starts_with("activate ")
            || lower.starts_with("deactivate ")
            || lower.starts_with("destroy ")
            || lower.starts_with("title ")
            || lower.starts_with("title:")
        {
            continue;
        }

        if let Some(rest) = strip_prefix_ci(line, "create participant ") {
            add_participant(rest, false, &mut participants, &mut p_index)?;
            continue;
        }
        if let Some(rest) = strip_prefix_ci(line, "create actor ") {
            add_participant(rest, true, &mut participants, &mut p_index)?;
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
            push_step(&mut steps, step)?;
            continue;
        }

        for kw in [
            "loop", "alt", "opt", "par", "critical", "break", "rect", "box",
        ] {
            if lower == kw || lower.starts_with(&format!("{kw} ")) {
                let label = clean_label(line[kw.len()..].trim());
                push_step(
                    &mut steps,
                    SequenceStep::BlockStart {
                        kind: kw.to_owned(),
                        label,
                    },
                )?;
                block_depth += 1;
                continue 'lines;
            }
        }

        for div_kw in ["else", "and", "option"] {
            if lower == div_kw || lower.starts_with(&format!("{div_kw} ")) {
                if block_depth == 0 {
                    return Err(MermaidError::Parse(format!(
                        "unexpected `{line}` outside a sequence block"
                    )));
                }
                push_step(
                    &mut steps,
                    SequenceStep::BlockDivider {
                        label: clean_label(line[div_kw.len()..].trim()),
                    },
                )?;
                continue 'lines;
            }
        }

        if lower == "end" {
            if block_depth == 0 {
                return Err(MermaidError::Parse(
                    "unexpected `end` without matching sequence block".into(),
                ));
            }
            block_depth -= 1;
            push_step(&mut steps, SequenceStep::BlockEnd)?;
            continue;
        }

        let msg = parse_message(line, &mut participants, &mut p_index)?;
        push_step(&mut steps, msg)?;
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

    Ok(SequenceIr {
        participants,
        steps,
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

fn push_step(steps: &mut Vec<SequenceStep>, step: SequenceStep) -> Result<(), MermaidError> {
    if steps.len() >= MAX_EDGES {
        return Err(MermaidError::BudgetExceeded(format!(
            "sequence diagram exceeds maximum of {MAX_EDGES} steps"
        )));
    }
    steps.push(step);
    Ok(())
}

fn add_participant(
    rest: &str,
    is_actor: bool,
    participants: &mut Vec<SequenceParticipant>,
    p_index: &mut HashMap<String, usize>,
) -> Result<usize, MermaidError> {
    let trimmed = rest.trim();
    let (id, label) = if let Some(pos) = find_as_separator(trimmed) {
        (
            clean_label(trimmed[..pos].trim()),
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
    participants.push(SequenceParticipant {
        id: id.clone(),
        label,
        is_actor,
    });
    p_index.insert(id, idx);
    Ok(idx)
}

fn find_as_separator(s: &str) -> Option<usize> {
    let lower = s.to_ascii_lowercase();
    lower.find(" as ")
}

fn ensure_participant(
    raw: &str,
    participants: &mut Vec<SequenceParticipant>,
    p_index: &mut HashMap<String, usize>,
) -> Result<usize, MermaidError> {
    let id = raw
        .trim()
        .trim_start_matches(['+', '-'])
        .trim_end_matches(['+', '-'])
        .trim()
        .to_owned();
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
    participants.push(SequenceParticipant {
        id: id.clone(),
        label: clean_label(&id),
        is_actor: false,
    });
    p_index.insert(id, idx);
    Ok(idx)
}

fn parse_note(
    rest: &str,
    participants: &mut Vec<SequenceParticipant>,
    p_index: &mut HashMap<String, usize>,
) -> Result<SequenceStep, MermaidError> {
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
    Ok(SequenceStep::Note {
        from: a.min(b),
        to: a.max(b),
        text: clean_label(text),
    })
}

fn parse_message(
    line: &str,
    participants: &mut Vec<SequenceParticipant>,
    p_index: &mut HashMap<String, usize>,
) -> Result<SequenceStep, MermaidError> {
    let (lhs, label) = match line.split_once(':') {
        Some((a, b)) => (a.trim(), clean_label(b)),
        None => (line.trim(), String::new()),
    };

    let operators: &[(&str, SequenceArrowKind)] = &[
        ("-->>", SequenceArrowKind::Dashed),
        ("->>", SequenceArrowKind::Solid),
        ("<<-->>", SequenceArrowKind::Dashed),
        ("<<->>", SequenceArrowKind::Solid),
        ("--x", SequenceArrowKind::DashedCross),
        ("-x", SequenceArrowKind::SolidCross),
        ("--)", SequenceArrowKind::Dashed),
        ("-)", SequenceArrowKind::Solid),
        ("-->", SequenceArrowKind::Dashed),
        ("->", SequenceArrowKind::Solid),
    ];

    for &(op, kind) in operators {
        if let Some(pos) = lhs.find(op) {
            let from_raw = lhs[..pos].trim();
            let to_raw = lhs[pos + op.len()..].trim();
            let activate_target = to_raw.starts_with('+') || to_raw.ends_with('+');
            let deactivate_source = to_raw.starts_with('-') || from_raw.ends_with('-');
            let from = ensure_participant(from_raw, participants, p_index)?;
            let to = ensure_participant(to_raw, participants, p_index)?;
            return Ok(SequenceStep::Message {
                from,
                to,
                label,
                kind,
                activate_target,
                deactivate_source,
            });
        }
    }

    Err(MermaidError::Parse(format!(
        "unrecognized sequence diagram statement `{line}`"
    )))
}

pub fn layout(ir: &SequenceIr) -> String {
    let participants = &ir.participants;
    let steps = &ir.steps;
    let n = participants.len();
    let pad_x = 36.0;
    let top_y = 20.0;

    let box_sizes: Vec<(f64, f64)> = participants
        .iter()
        .map(|p| {
            let (tw, th) = estimate_multiline_text_size(&p.label, 13.0, 17.0);
            ((tw + 34.0).max(116.0), (th + 18.0).max(40.0))
        })
        .collect();
    let box_h = box_sizes.iter().map(|s| s.1).fold(40.0_f64, f64::max);
    let bottom_box_h = (box_h - 4.0).max(34.0);
    let step_h = 52.0;

    let mut gaps = vec![68.0_f64; n.saturating_sub(1)];
    for step in steps {
        if let SequenceStep::Message {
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
        let w = box_sizes[i].0;
        centers[i] = cursor + w / 2.0;
        cursor += w;
        if i + 1 < n {
            let min_gap = (gaps[i] - (box_sizes[i].0 + box_sizes[i + 1].0) / 2.0).max(40.0);
            cursor += min_gap;
        }
    }
    let total_w = (cursor + pad_x).max(320.0);

    let mut y = top_y + box_h + 26.0;
    let mut row_ys: Vec<f64> = Vec::with_capacity(steps.len());
    for step in steps {
        row_ys.push(y);
        y += match step {
            SequenceStep::Message {
                from, to, label, ..
            } => {
                let (_, lh) = estimate_multiline_text_size(label, 11.5, 15.0);
                let extra = (lh - 15.0).max(0.0);
                if from == to {
                    step_h + 10.0 + extra
                } else {
                    step_h + extra
                }
            }
            SequenceStep::Note { text, .. } => {
                let (_, lh) = estimate_multiline_text_size(text, 11.5, 15.0);
                (lh + 28.0).max(44.0)
            }
            SequenceStep::BlockStart { .. } => 28.0,
            SequenceStep::BlockDivider { .. } => 24.0,
            SequenceStep::BlockEnd => 14.0,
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
            SequenceStep::BlockStart { kind, label } => {
                open_blocks.push((
                    open_blocks.len(),
                    row_ys[idx] - 12.0,
                    kind.clone(),
                    label.clone(),
                ));
            }
            SequenceStep::BlockEnd => {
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
        let w = box_sizes[i].0;
        let x = centers[i] - w / 2.0;
        let top_class = if p.is_actor || (i + 1 == n && n >= 3) {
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
            SequenceStep::Message {
                from,
                to,
                label,
                kind,
                ..
            } => {
                let x1 = centers[*from];
                let x2 = centers[*to];
                let dashed = matches!(
                    kind,
                    SequenceArrowKind::Dashed | SequenceArrowKind::DashedCross
                );
                let cross = matches!(
                    kind,
                    SequenceArrowKind::SolidCross | SequenceArrowKind::DashedCross
                );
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
            SequenceStep::Note { from, to, text } => {
                let left = centers[*from] - 54.0;
                let right = centers[*to] + 54.0;
                let (tw, th) = estimate_multiline_text_size(text, 11.5, 15.0);
                let w = (right - left).max(tw + 24.0);
                let h = (th + 14.0).max(28.0);
                let cx = (centers[*from] + centers[*to]) / 2.0;
                svg.rect(cx - w / 2.0, ry - h / 2.0, w, h, 4.0, "md-note-box");
                svg.text(cx, ry, text, "middle", "md-edge-label");
            }
            SequenceStep::BlockDivider { label } => {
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
            SequenceStep::BlockStart { .. } | SequenceStep::BlockEnd => {}
        }
    }

    svg.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_control_blocks_and_nested_alt() {
        let src = "\
sequenceDiagram
    participant UI
    participant Core
    participant CLI
    UI->>Core: query
    alt fresh
        Core-->>UI: cached
    else stale
        alt daemon busy
            Core-->>UI: pending
        else idle
            Core->>CLI: build
            CLI-->>Core: done
        end
    end
    loop Heartbeat
        UI->>Core: ping
    end
";
        let ir = parse(src).expect("nested alt and loop blocks must parse");
        assert_eq!(ir.participants.len(), 3);
        let starts: Vec<&str> = ir
            .steps
            .iter()
            .filter_map(|s| match s {
                SequenceStep::BlockStart { kind, .. } => Some(kind.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(starts, vec!["alt", "alt", "loop"]);
        let svg = layout(&ir);
        assert!(svg.contains("alt [fresh]"));
        assert!(svg.contains("loop [Heartbeat]"));
    }

    #[test]
    fn parses_leading_and_trailing_activation_shorthands() {
        let src = "\
sequenceDiagram
    Alice->>+Bob: Hello
    Bob-->>-Alice: World
";
        let ir = parse(src).expect("activation shorthands must parse");
        let ids: Vec<&str> = ir.participants.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, vec!["Alice", "Bob"]);
        assert!(matches!(
            ir.steps[0],
            SequenceStep::Message {
                from: 0,
                to: 1,
                activate_target: true,
                ..
            }
        ));
        assert!(matches!(
            ir.steps[1],
            SequenceStep::Message {
                from: 1,
                to: 0,
                deactivate_source: true,
                ..
            }
        ));
    }

    #[test]
    fn rejects_unclosed_control_block() {
        let src = "sequenceDiagram\n  loop Forever\n    Alice->>Bob: hi";
        assert!(matches!(parse(src), Err(MermaidError::Parse(_))));
    }
}
