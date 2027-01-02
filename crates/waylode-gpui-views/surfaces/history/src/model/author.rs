// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! One colour and up to two letters for a person. Ported from
//! `src/lib/authors/authorIdentity.ts`; the colour follows the address, so a
//! renamed person keeps it.

#[derive(Clone, Debug, PartialEq)]
pub struct Identity {
    pub key: String,
    /// Degrees on the colour wheel, 0 to 360.
    pub hue: f32,
    pub initials: String,
}

fn bounded(text: &str) -> &str {
    let text = text.trim();
    text.char_indices()
        .nth(512)
        .map_or(text, |(end, _)| &text[..end])
}

/// What tells two people apart: the address, or the name without one.
pub fn key<'a>(name: &'a str, email: &'a str) -> &'a str {
    match bounded(email) {
        "" => bounded(name),
        email => email,
    }
}

pub fn identity(name: &str, email: &str) -> Identity {
    let key = key(name, email);
    let hash = key.encode_utf16().fold(0x811c_9dc5_u32, |hash, unit| {
        (hash ^ u32::from(unit)).wrapping_mul(0x0100_0193)
    });
    Identity {
        key: key.to_string(),
        hue: ((f64::from(hash) * 137.508) % 360.0) as f32,
        initials: initials(name, email),
    }
}

fn initials(name: &str, email: &str) -> String {
    let local = email.split_once('@').map_or(
        email,
        |(local, _)| if local.is_empty() { email } else { local },
    );
    let source = if name.trim().is_empty() { local } else { name };
    let words: Vec<&str> = source
        .split(|c: char| c.is_whitespace() || "._@-+[]()".contains(c))
        .filter(|word| word.chars().next().is_some_and(is_letter))
        .collect();
    let letters = match words.as_slice() {
        [] => return "?".into(),
        [only] => first_letter(only).to_string(),
        [first, .., last] => format!("{}{}", first_letter(first), first_letter(last)),
    };
    letters.to_uppercase()
}

fn is_letter(c: char) -> bool {
    c.is_alphanumeric() || matches!(c as u32, 0x2600..=0x27bf | 0x2b00..=0x2bff | 0x1f000..=0x1faff)
}

/// The first letter with the marks that belong to it.
fn first_letter(word: &str) -> &str {
    let mut joined = false;
    let end = word.char_indices().skip(1).find(|(_, c)| {
        let mark =
            matches!(*c as u32, 0x0300..=0x036f | 0x200d | 0xfe00..=0xfe0f | 0x1f3fb..=0x1f3ff);
        let part = mark || joined;
        joined = *c == '\u{200d}';
        !part
    });
    end.map_or(word, |(at, _)| &word[..at])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn letters(name: &str, email: &str) -> String {
        identity(name, email).initials
    }

    #[test]
    fn takes_the_first_and_last_word() {
        assert_eq!(letters("Ada Lovelace", "ada@example.com"), "AL");
        assert_eq!(letters("ada", "ada@example.com"), "A");
        assert_eq!(letters("", "ada.lovelace@example.com"), "AL");
        for (name, email) in [("", ""), ("   ", "   "), ("- . -", "..@..")] {
            assert_eq!(letters(name, email), "?");
        }
        assert_eq!(letters("🚀", "rocket@example.com"), "🚀");
        assert_eq!(letters("日本語", "x"), "日");
    }

    #[test]
    fn a_renamed_person_keeps_the_colour() {
        let before = identity("Grace B. Hopper", "grace@navy.mil");
        let after = identity("Rear Admiral Hopper", "grace@navy.mil");
        assert_eq!(after.hue, before.hue);
        assert_eq!(after.initials, "RH");
    }

    #[test]
    fn people_with_one_name_differ_by_address() {
        let a = identity("Pat", "pat@a.example");
        let b = identity("Pat", "pat@b.example");
        assert_ne!(a.key, b.key);
        assert!((a.hue - b.hue).abs() > 1.0);
    }

    #[test]
    fn a_hue_is_always_on_the_wheel() {
        let long = "x".repeat(10_000);
        for (name, email) in [("", ""), ("\0\0", "😀"), (&long, &long), ("مرحبا", "")] {
            let hue = identity(name, email).hue;
            assert!((0.0..360.0).contains(&hue));
        }
    }
}
