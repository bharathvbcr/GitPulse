//! Shared regex safety checks and numeric-aware natural string ordering.
//!
//! Keeps the Rust `WorkspaceTreeService` and `DocumentBufferService` in exact
//! parity with `src/lib/text/lineSearch.ts` (`hasUnboundedNesting`) and
//! `src/lib/files/fileTree.ts` (`Intl.Collator(undefined, { numeric: true, sensitivity: "base" })`).

use std::cmp::Ordering;

/// Detects the two exponential-backtracking regex shapes refused by the frontend
/// (`src/lib/text/lineSearch.ts::hasUnboundedNesting`):
/// 1. Nested quantifier: a repeating quantifier applied to a group whose body
///    can match variable lengths (`*`, `+`, `?`, `{n,}`, `{n,m}` with `n != m`).
/// 2. Ambiguous alternation under a repeating quantifier: a quantified group
///    whose top-level branches can begin with the same character or class.
pub fn has_unbounded_nesting(pattern: &str) -> bool {
    let bytes = pattern.as_bytes();
    let mut opens: Vec<usize> = Vec::new();
    let mut in_class = false;
    let mut i = 0;

    while i < bytes.len() {
        let ch = bytes[i];
        if ch == b'\\' {
            i += 2;
            continue;
        }
        if in_class {
            if ch == b']' {
                in_class = false;
            }
            i += 1;
            continue;
        }
        if ch == b'[' {
            in_class = true;
            i += 1;
            continue;
        }
        if ch == b'(' {
            opens.push(i);
            i += 1;
            continue;
        }
        if ch == b')' {
            if let Some(start) = opens.pop() {
                if group_repeats(pattern, i) {
                    let raw_body = &pattern[start + 1..i];
                    let body = strip_group_prefix(raw_body);
                    if body_is_variable_length(body) || alternation_is_ambiguous(body) {
                        return true;
                    }
                }
            }
        }
        i += 1;
    }

    false
}

/// True when the quantifier immediately following `)` at `close_index` can
/// repeat the group more than once (`*`, `+`, `{n}` with `n >= 2`, `{n,}`,
/// `{n,m}` with `m >= 2`).
fn group_repeats(pattern: &str, close_index: usize) -> bool {
    let rest = &pattern[close_index + 1..];
    let mut chars = rest.as_bytes().iter().copied();
    let Some(next) = chars.next() else {
        return false;
    };
    if next == b'*' || next == b'+' {
        return true;
    }
    if next != b'{' {
        return false;
    }
    let Some(close_brace) = rest.find('}') else {
        return false;
    };
    let inner = &rest[1..close_brace];
    if let Some((min_s, max_s)) = inner.split_once(',') {
        if !min_s.bytes().all(|b| b.is_ascii_digit()) || !max_s.bytes().all(|b| b.is_ascii_digit())
        {
            return false;
        }
        if max_s.is_empty() {
            return true; // `{n,}`
        }
        max_s.parse::<usize>().is_ok_and(|m| m >= 2)
    } else {
        if inner.is_empty() || !inner.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
        inner.parse::<usize>().is_ok_and(|n| n >= 2)
    }
}

/// Strips non-capturing / lookaround / named group openers (`?:`, `?=`, `?!`,
/// `?<=`, `?<!`, `?<name>`).
fn strip_group_prefix(raw: &str) -> &str {
    let Some(after_q) = raw.strip_prefix('?') else {
        return raw;
    };
    if let Some(rest) = after_q
        .strip_prefix(':')
        .or_else(|| after_q.strip_prefix('='))
        .or_else(|| after_q.strip_prefix('!'))
    {
        return rest;
    }
    if let Some(after_lt) = after_q.strip_prefix('<') {
        if let Some(rest) = after_lt
            .strip_prefix('=')
            .or_else(|| after_lt.strip_prefix('!'))
        {
            return rest;
        }
        if let Some(gt) = after_lt.find('>') {
            let name = &after_lt[..gt];
            let mut chars = name.chars();
            if let Some(first) = chars.next() {
                if (first.is_ascii_alphabetic() || first == '_' || first == '$')
                    && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
                {
                    return &after_lt[gt + 1..];
                }
            }
        }
    }
    raw
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FirstAtom {
    Char(char),
    Class,
    Wide,
}

fn alternation_is_ambiguous(raw_body: &str) -> bool {
    let body = strip_group_prefix(raw_body);
    let branches = split_top_level_alternatives(body);
    if branches.len() < 2 {
        return false;
    }
    let atoms: Vec<FirstAtom> = branches.iter().map(|b| first_atom(b)).collect();
    for i in 0..atoms.len() {
        for j in (i + 1)..atoms.len() {
            if atoms_can_overlap(atoms[i], atoms[j]) {
                return true;
            }
        }
    }
    false
}

fn split_top_level_alternatives(body: &str) -> Vec<&str> {
    let bytes = body.as_bytes();
    let mut parts = Vec::new();
    let mut depth: usize = 0;
    let mut in_class = false;
    let mut start = 0;
    let mut i = 0;

    while i < bytes.len() {
        let ch = bytes[i];
        if ch == b'\\' {
            i += 2;
            continue;
        }
        if in_class {
            if ch == b']' {
                in_class = false;
            }
            i += 1;
            continue;
        }
        if ch == b'[' {
            in_class = true;
            i += 1;
            continue;
        }
        if ch == b'(' {
            depth += 1;
        } else if ch == b')' {
            depth = depth.saturating_sub(1);
        } else if ch == b'|' && depth == 0 {
            parts.push(&body[start..i]);
            start = i + 1;
        }
        i += 1;
    }
    parts.push(&body[start..]);
    parts
}

fn first_atom(branch: &str) -> FirstAtom {
    let mut chars = branch.chars();
    let Some(ch) = chars.next() else {
        return FirstAtom::Wide;
    };
    if ch == '\\' {
        let Some(next) = chars.next() else {
            return FirstAtom::Wide;
        };
        return match next {
            'd' | 'D' | 'w' | 'W' | 's' | 'S' | 'b' | 'B' => FirstAtom::Class,
            _ => FirstAtom::Char(next),
        };
    }
    if ch == '[' {
        return FirstAtom::Class;
    }
    if matches!(ch, '.' | '(' | '^' | '$') {
        return FirstAtom::Wide;
    }
    FirstAtom::Char(ch)
}

fn atoms_can_overlap(a: FirstAtom, b: FirstAtom) -> bool {
    match (a, b) {
        (FirstAtom::Wide, _) | (_, FirstAtom::Wide) => true,
        (FirstAtom::Char(ca), FirstAtom::Char(cb)) => ca == cb,
        _ => true,
    }
}

fn body_is_variable_length(body: &str) -> bool {
    let bytes = body.as_bytes();
    let mut in_class = false;
    let mut i = 0;

    while i < bytes.len() {
        let ch = bytes[i];
        if ch == b'\\' {
            i += 2;
            continue;
        }
        if in_class {
            if ch == b']' {
                in_class = false;
            }
            i += 1;
            continue;
        }
        if ch == b'[' {
            in_class = true;
            i += 1;
            continue;
        }
        let opens_group = i > 0 && bytes[i - 1] == b'(';
        if matches!(ch, b'*' | b'+' | b'?') && !opens_group {
            return true;
        }
        if ch == b'{' {
            let rest = &body[i + 1..];
            if let Some(close) = rest.find('}') {
                let inner = &rest[..close];
                if let Some((min_s, max_s)) = inner.split_once(',') {
                    if min_s.bytes().all(|b| b.is_ascii_digit())
                        && max_s.bytes().all(|b| b.is_ascii_digit())
                        && min_s != max_s
                    {
                        return true;
                    }
                }
            }
        }
        i += 1;
    }
    false
}

/// Numeric-aware, base/case-insensitive natural ordering matching
/// `new Intl.Collator(undefined, { numeric: true, sensitivity: "base" })`.
///
/// Runs of ASCII digits are compared by numeric value (stripping leading zeros,
/// comparing digit length then lexicographically to handle arbitrarily large
/// numbers without overflow). Non-digit characters are compared case-insensitively
/// (`to_lowercase()`), with exact code-point comparison as a deterministic final
/// tie-breaker.
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let mut ia = a.char_indices().peekable();
    let mut ib = b.char_indices().peekable();

    while let (Some(&(pos_a, ca)), Some(&(pos_b, cb))) = (ia.peek(), ib.peek()) {
        if ca.is_ascii_digit() && cb.is_ascii_digit() {
            let mut end_a = pos_a;
            while let Some(&(p, c)) = ia.peek() {
                if c.is_ascii_digit() {
                    end_a = p + c.len_utf8();
                    ia.next();
                } else {
                    break;
                }
            }
            let mut end_b = pos_b;
            while let Some(&(p, c)) = ib.peek() {
                if c.is_ascii_digit() {
                    end_b = p + c.len_utf8();
                    ib.next();
                } else {
                    break;
                }
            }
            let num_a = &a[pos_a..end_a];
            let num_b = &b[pos_b..end_b];
            let trimmed_a = num_a.trim_start_matches('0');
            let trimmed_b = num_b.trim_start_matches('0');
            let ord = trimmed_a
                .len()
                .cmp(&trimmed_b.len())
                .then_with(|| trimmed_a.cmp(trimmed_b));
            if ord != Ordering::Equal {
                return ord;
            }
            continue;
        }

        ia.next();
        ib.next();

        let la = ca.to_lowercase();
        let lb = cb.to_lowercase();
        let ord = la.cmp(lb);
        if ord != Ordering::Equal {
            return ord;
        }
    }

    match (ia.peek().is_some(), ib.peek().is_some()) {
        (false, true) => Ordering::Less,
        (true, false) => Ordering::Greater,
        _ => Ordering::Equal,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_nested_quantifiers_and_ambiguous_alternations() {
        assert!(has_unbounded_nesting("(a+)+"));
        assert!(has_unbounded_nesting(r"(\w+)+$"));
        assert!(has_unbounded_nesting("([a-z]*\\s*)+"));
        assert!(has_unbounded_nesting("(a|a)*$"));
        assert!(has_unbounded_nesting("(?:aa|a)*$"));
        assert!(has_unbounded_nesting("(aa?)*"));
        assert!(has_unbounded_nesting(r"(?:\w|(\w+){2,4}){3}$"));

        assert!(!has_unbounded_nesting(r"(\d+)"));
        assert!(!has_unbounded_nesting("(foo|bar)+"));
        assert!(!has_unbounded_nesting(r"^[a-z0-9_]+\.rs$"));
        assert!(!has_unbounded_nesting("(?:src|tests)/.*\\.ts$"));
    }

    #[test]
    fn natural_cmp_matches_numeric_base_insensitive_order() {
        let mut names = vec!["file10.ts", "file2.ts", "File1.ts", "file20.ts", "alpha.ts"];
        names.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(
            names,
            vec!["alpha.ts", "File1.ts", "file2.ts", "file10.ts", "file20.ts"]
        );
    }
}
