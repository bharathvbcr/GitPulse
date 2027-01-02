// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! A unified diff of two texts held here. Comparing a version with the current
//! file needs it: the current side can be a draft and the old side can have
//! another name, and Git's own diff sees neither.

const CONTEXT: usize = 3;
/// Edits searched for before the changed middle is shown as one replacement.
/// The result is still a correct diff, only not the shortest one.
pub const MAX_EDITS: usize = 3000;

struct Side<'a> {
    lines: Vec<&'a str>,
    /// The last line has no line break.
    open: bool,
}

fn side_of(text: &str) -> Side<'_> {
    if text.is_empty() {
        return Side {
            lines: Vec::new(),
            open: false,
        };
    }
    match text.strip_suffix('\n') {
        Some(text) => Side {
            lines: text.split('\n').collect(),
            open: false,
        },
        None => Side {
            lines: text.split('\n').collect(),
            open: true,
        },
    }
}

/// A line and whether it is the last one without its break: that differs from
/// the same line with one.
type Keyed<'a> = (&'a str, bool);

fn keyed<'a>(side: &Side<'a>) -> Vec<Keyed<'a>> {
    let last = side.lines.len();
    let lines = side.lines.iter().enumerate();
    lines
        .map(|(at, line)| (*line, side.open && at + 1 == last))
        .collect()
}

#[derive(Clone, Copy)]
struct Op<'a> {
    sign: char,
    line: Keyed<'a>,
}

/// Myers' shortest edit script, as the pairs of equal lines; `None` past the
/// edit budget.
fn matches(a: &[Keyed], b: &[Keyed]) -> Option<Vec<(usize, usize)>> {
    let limit = (a.len() + b.len()).min(MAX_EDITS) as isize;
    let offset = limit + 1;
    let mut furthest = vec![0isize; (2 * limit + 3) as usize];
    let mut trace: Vec<Vec<isize>> = Vec::new();
    let (a_len, b_len) = (a.len() as isize, b.len() as isize);
    for edits in 0..=limit {
        let row = (offset - edits - 1) as usize..(offset + edits + 2) as usize;
        trace.push(furthest[row].to_vec());
        for k in (-edits..=edits).step_by(2) {
            let at = |k: isize| furthest[(offset + k) as usize];
            let down = k == -edits || (k != edits && at(k - 1) < at(k + 1));
            let mut x = if down { at(k + 1) } else { at(k - 1) + 1 };
            let mut y = x - k;
            while x < a_len && y < b_len && a[x as usize] == b[y as usize] {
                x += 1;
                y += 1;
            }
            furthest[(offset + k) as usize] = x;
            if x >= a_len && y >= b_len {
                return Some(walk_back(&trace, edits, x, y));
            }
        }
    }
    None
}

fn walk_back(trace: &[Vec<isize>], edits: isize, x: isize, y: isize) -> Vec<(usize, usize)> {
    let (mut x, mut y) = (x, y);
    let mut pairs = Vec::new();
    for d in (0..=edits).rev() {
        let at = |diagonal: isize| trace[d as usize][(diagonal + d + 1) as usize];
        let diagonal = x - y;
        let (start, before, before_y) = if d == 0 {
            (0, 0, 0)
        } else if diagonal == -d || (diagonal != d && at(diagonal - 1) < at(diagonal + 1)) {
            let before = at(diagonal + 1);
            (before, before, before - (diagonal + 1))
        } else {
            let before = at(diagonal - 1);
            (before + 1, before, before - (diagonal - 1))
        };
        while x > start {
            x -= 1;
            y -= 1;
            pairs.push((x as usize, y as usize));
        }
        (x, y) = (before, before_y);
    }
    pairs.reverse();
    pairs
}

fn script<'a>(from: &'a str, to: &'a str) -> Vec<Op<'a>> {
    let (left, right) = (keyed(&side_of(from)), keyed(&side_of(to)));
    let same = |(a, b): &(&Keyed, &Keyed)| a == b;
    let head = left.iter().zip(&right).take_while(same).count();
    let (rest_l, rest_r) = (&left[head..], &right[head..]);
    let tail = rest_l
        .iter()
        .rev()
        .zip(rest_r.iter().rev())
        .take_while(same)
        .count();
    let (end_l, end_r) = (left.len() - tail, right.len() - tail);
    let middle = matches(&left[head..end_l], &right[head..end_r]).unwrap_or_default();
    let mut ops = Vec::with_capacity(left.len() + right.len());
    let op = |sign, line| Op { sign, line };
    ops.extend(left[..head].iter().map(|it| op(' ', *it)));
    let (mut x, mut y) = (head, head);
    let pairs = middle.into_iter().map(|(i, j)| (i + head, j + head));
    for (i, j) in pairs.chain([(end_l, end_r)]) {
        ops.extend(left[x..i].iter().map(|it| op('-', *it)));
        ops.extend(right[y..j].iter().map(|it| op('+', *it)));
        (x, y) = (i, j);
        if i < end_l {
            ops.push(op(' ', left[i]));
            (x, y) = (i + 1, j + 1);
        }
    }
    ops.extend(left[end_l..].iter().map(|it| op(' ', *it)));
    ops
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Compared {
    pub text: String,
    /// Line endings that differ are not in the text.
    pub endings_ignored: bool,
}

/// The comparison a person asks for. CRLF and LF count as the same line break:
/// a draft typed here holds LF whatever its file has, and `autocrlf` commits LF
/// for a CRLF file, so comparing the bytes would mark every line as changed.
pub fn compare_texts(from: &str, to: &str) -> Compared {
    let (before, after) = (from.replace("\r\n", "\n"), to.replace("\r\n", "\n"));
    let one_side = (before == from) != (after == to);
    Compared {
        endings_ignored: from != to && (before == after || one_side),
        text: unified_text_diff(&before, &after),
    }
}

/// The hunks alone, without file headers; empty when the texts are the same.
pub fn unified_text_diff(from: &str, to: &str) -> String {
    if from == to {
        return String::new();
    }
    let ops = script(from, to);
    let mut out = String::new();
    let (mut old_no, mut new_no, mut at) = (1, 1, 0);
    while at < ops.len() {
        if ops[at].sign == ' ' {
            at += 1;
            old_no += 1;
            new_no += 1;
            continue;
        }
        let start = at.saturating_sub(CONTEXT);
        let (mut end, mut quiet) = (at, 0);
        while end < ops.len() && quiet <= 2 * CONTEXT {
            quiet = if ops[end].sign == ' ' { quiet + 1 } else { 0 };
            end += 1;
        }
        end -= quiet.saturating_sub(CONTEXT);
        // The lines before the change in this hunk were already counted.
        let (old_start, new_start) = (old_no - (at - start), new_no - (at - start));
        let hunk = &ops[start..end];
        let old_count = hunk.iter().filter(|it| it.sign != '+').count();
        let new_count = hunk.iter().filter(|it| it.sign != '-').count();
        let old_at = old_start - usize::from(old_count == 0);
        let new_at = new_start - usize::from(new_count == 0);
        out.push_str(&format!(
            "@@ -{old_at},{old_count} +{new_at},{new_count} @@\n"
        ));
        for op in hunk {
            out.push(op.sign);
            out.push_str(op.line.0);
            out.push('\n');
            if op.line.1 {
                out.push_str("\\ No newline at end of file\n");
            }
        }
        old_no = old_start + old_count;
        new_no = new_start + new_count;
        at = end;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    /// Lets Git itself judge the patch: applied to `from`, it must give `to`.
    fn applied(from: &str, to: &str) -> String {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("f"), from).unwrap();
        let patch = format!("--- a/f\n+++ b/f\n{}", unified_text_diff(from, to));
        std::fs::write(dir.path().join("p"), patch).unwrap();
        let out = Command::new("git")
            .args(["-c", "core.autocrlf=false", "apply", "p"])
            .current_dir(dir.path())
            .env("GIT_CEILING_DIRECTORIES", dir.path().parent().unwrap())
            .output()
            .unwrap();
        let why = String::from_utf8_lossy(&out.stderr).into_owned();
        assert!(out.status.success(), "{why}");
        std::fs::read_to_string(dir.path().join("f")).unwrap()
    }

    fn numbered(count: usize) -> Vec<String> {
        (0..count).map(|it| format!("line {it}")).collect()
    }

    fn joined(lines: &[String]) -> String {
        format!("{}\n", lines.join("\n"))
    }

    #[test]
    fn changes_that_share_their_context_are_one_hunk() {
        assert_eq!(unified_text_diff("a\nb\n", "a\nb\n"), "");
        let lines = numbered(30);
        let with = |at: [usize; 2]| {
            let mut out = lines.clone();
            out[at[0]] = "x".into();
            out[at[1]] = "y".into();
            unified_text_diff(&joined(&lines), &joined(&out))
        };
        assert_eq!(with([10, 16]).matches("\n@@").count(), 0);
        let far = with([3, 20]);
        let heads: Vec<&str> = far.lines().filter(|it| it.starts_with("@@")).collect();
        assert_eq!(heads, ["@@ -1,7 +1,7 @@", "@@ -18,7 +18,7 @@"]);
    }

    #[test]
    fn it_finds_the_short_edit_not_a_wholesale_replacement() {
        let diff = unified_text_diff("a\nb\nc\nd\ne\n", "a\nc\nd\nX\ne\n");
        assert_eq!(diff, "@@ -1,5 +1,5 @@\n a\n-b\n c\n d\n+X\n e\n");
    }

    #[test]
    fn git_accepts_the_patch_at_the_edges() {
        let cases = [
            ("", "a\nb\n"),
            ("a\nb\n", "b\n"),
            ("a\nb\n", "a\nb"),
            ("a\nb", "a\nb\n"),
            ("a\nb\nc", "x\nb\nc"),
            ("a\r\nb\r\n", "a\r\nc\r\n"),
        ];
        for (from, to) in cases {
            assert_eq!(applied(from, to), to, "{from:?}");
        }
    }

    #[test]
    fn git_accepts_scattered_random_edits() {
        let mut seed = 7u64;
        let mut random = |n: u64| {
            seed = seed * 48271 % 2_147_483_647;
            seed % n
        };
        for _ in 0..12 {
            let from: Vec<String> = (0..60).map(|_| format!("l{}", random(9))).collect();
            let mut to = Vec::new();
            for line in &from {
                if random(5) == 0 {
                    continue;
                }
                to.push(line.clone());
                if random(5) == 0 {
                    to.push(format!("n{}", random(9)));
                }
            }
            assert_eq!(applied(&joined(&from), &joined(&to)), joined(&to));
        }
    }

    #[test]
    fn a_crlf_version_is_compared_with_an_lf_draft_by_its_lines() {
        let crlf = "a\r\nb\r\nc\r\n";
        let compared = |to: &str| {
            let it = compare_texts(crlf, to);
            (it.text, it.endings_ignored)
        };
        let change = "@@ -1,3 +1,3 @@\n a\n-b\n+B\n c\n".to_string();
        assert_eq!(compared("a\nB\nc\n"), (change.clone(), true));
        assert_eq!(compared("a\nb\nc\n"), (String::new(), true));
        assert_eq!(compared(crlf), (String::new(), false));
        assert_eq!(compared("a\r\nB\r\nc\r\n"), (change, false));
        assert!(!compare_texts("a\n", "b\n").endings_ignored);
    }

    #[test]
    fn it_stays_correct_past_the_edit_budget() {
        let side = |word: &str| -> String {
            let lines = numbered(MAX_EDITS);
            joined(
                &lines
                    .iter()
                    .map(|it| format!("{word} {it}"))
                    .collect::<Vec<_>>(),
            )
        };
        let (from, to) = (side("old"), side("new"));
        assert_eq!(applied(&from, &to), to);
    }
}
