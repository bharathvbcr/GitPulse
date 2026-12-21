// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Credentials taken out of a session's output before it is saved.
//!
//! The writer feeds each chunk through the session's [`StreamRedactor`] and
//! saves what comes back. A secret can be split across chunks anywhere, so an
//! unfinished line is held until its end arrives, the session closes, or the
//! line grows past [`HELD_MAX`]. What is held is never on disk; a read of a
//! running session gets it from [`StreamRedactor::held`].

use super::key_marker;
use crate::terminal::orchestrate::scrub_screen_text;

/// Most bytes of an unfinished line held back. A longer line is saved in
/// pieces, each keeping its last [`OVERLAP`] bytes for the next look.
const HELD_MAX: usize = 16 * 1024;
/// How much of a long line's piece is held for the next one, so a secret that
/// crosses the cut is still seen whole. A single secret longer than this, in a
/// line longer than [`HELD_MAX`], is the one shape that can be cut in two.
const OVERLAP: usize = 4 * 1024;
/// Most output taken as the body of a private key whose closing line has not
/// come. The largest keys in use are under 16 KiB; past this the opening line
/// was not a key's (a `grep` for one, a log about one), and what follows is
/// saved again rather than lost for the rest of the session.
const KEY_BODY_MAX: usize = 32 * 1024;
/// What stands in for a private key.
pub(super) const KEY_REDACTED: &str = "<private key redacted>";

#[derive(Default, Clone)]
pub(super) struct StreamRedactor {
    /// The unfinished line.
    line: Vec<u8>,
    /// Bytes left out since a private key's opening line, while inside one.
    in_key: Option<usize>,
}

impl StreamRedactor {
    /// Takes the next chunk and returns what may be saved now.
    pub(super) fn push(&mut self, mut chunk: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(chunk.len());
        while !chunk.is_empty() {
            let room = HELD_MAX - self.line.len();
            let look = &chunk[..chunk.len().min(room)];
            if let Some(end) = look.iter().position(|&b| b == b'\n') {
                self.line.extend_from_slice(&chunk[..=end]);
                chunk = &chunk[end + 1..];
                let line = std::mem::take(&mut self.line);
                self.whole_line(&line, &mut out);
            } else {
                self.line.extend_from_slice(look);
                chunk = &chunk[look.len()..];
                if self.line.len() >= HELD_MAX {
                    self.long_line(&mut out);
                }
            }
        }
        out
    }

    /// Lets go of the unfinished line, redacted, because something else is
    /// about to be written after it (a gap marker).
    pub(super) fn flush(&mut self) -> Vec<u8> {
        let line = std::mem::take(&mut self.line);
        let mut out = Vec::new();
        self.text(&String::from_utf8_lossy(&line), &mut out);
        out
    }

    /// The last of the output, when the session or the host ends.
    pub(super) fn finish(mut self) -> Vec<u8> {
        let mut out = self.flush();
        if self.in_key.is_some() {
            out.extend_from_slice(KEY_REDACTED.as_bytes());
        }
        out
    }

    /// What is held, as it would be saved if the output ended here. The
    /// redactor itself is left as it is.
    pub(super) fn held(&self) -> Vec<u8> {
        self.clone().finish()
    }

    /// Bytes of output taken in and not yet given back.
    pub(super) fn held_len(&self) -> usize {
        self.line.len()
    }

    /// One line with its ending. The ending is kept out of the redaction, whose
    /// patterns for a header's value run to the end of the text.
    fn whole_line(&mut self, line: &[u8], out: &mut Vec<u8>) {
        let body = line.strip_suffix(b"\n").unwrap_or(line);
        let body = body.strip_suffix(b"\r").unwrap_or(body);
        self.text(&String::from_utf8_lossy(body), out);
        if self.in_key.is_none() {
            out.extend_from_slice(&line[body.len()..]);
        }
    }

    /// A line that filled the buffer: saves all but its last [`OVERLAP`] bytes.
    fn long_line(&mut self, out: &mut Vec<u8>) {
        let mut raw = std::mem::take(&mut self.line);
        let partial = raw.split_off(complete_utf8(&raw));
        let mut safe = Vec::new();
        self.text(&String::from_utf8_lossy(&raw), &mut safe);
        if self.in_key.is_some() {
            // The body is left out; its end is kept in case the closing line
            // is cut there.
            out.extend_from_slice(&safe);
            self.line
                .extend_from_slice(&raw[raw.len().saturating_sub(OVERLAP)..]);
        } else {
            // Already redacted text is looked at again with what follows it:
            // what a redaction leaves is not itself a secret.
            let mut cut = safe.len().saturating_sub(OVERLAP);
            while cut < safe.len() && safe[cut] & 0xC0 == 0x80 {
                cut += 1;
            }
            out.extend_from_slice(&safe[..cut]);
            self.line.extend_from_slice(&safe[cut..]);
        }
        self.line.extend_from_slice(&partial);
    }

    fn text(&mut self, mut rest: &str, out: &mut Vec<u8>) {
        while !rest.is_empty() {
            if self.in_key.is_none() && !rest.contains("-----") {
                out.extend_from_slice(scrub_screen_text(rest).as_bytes());
                return;
            }
            let lower = rest.to_ascii_lowercase();
            match self.in_key {
                Some(left_out) => match key_marker(&lower, "-----end") {
                    Some((_, end)) => {
                        out.extend_from_slice(KEY_REDACTED.as_bytes());
                        self.in_key = None;
                        rest = &rest[end..];
                    }
                    None => {
                        let left_out = left_out + rest.len();
                        if left_out > KEY_BODY_MAX {
                            out.extend_from_slice(KEY_REDACTED.as_bytes());
                            self.in_key = None;
                        } else {
                            self.in_key = Some(left_out);
                        }
                        return;
                    }
                },
                None => {
                    let Some((start, end)) = key_marker(&lower, "-----begin") else {
                        out.extend_from_slice(scrub_screen_text(rest).as_bytes());
                        return;
                    };
                    out.extend_from_slice(scrub_screen_text(&rest[..start]).as_bytes());
                    self.in_key = Some(0);
                    rest = &rest[end..];
                }
            }
        }
    }
}

/// How much of `bytes` there is before a UTF-8 character cut off at its end.
fn complete_utf8(bytes: &[u8]) -> usize {
    let tail = bytes.len().saturating_sub(3);
    for at in (tail..bytes.len()).rev() {
        let width = match bytes[at] {
            0xC2..=0xDF => 2,
            0xE0..=0xEF => 3,
            0xF0..=0xF4 => 4,
            0x80..=0xBF => continue,
            _ => return bytes.len(),
        };
        return if at + width > bytes.len() {
            at
        } else {
            bytes.len()
        };
    }
    bytes.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN: &str = "ghp_0123456789abcdefghijklmnopqrstuvwxyzA";

    fn through(text: &[u8], cuts: &[usize]) -> String {
        let mut redactor = StreamRedactor::default();
        let mut out = Vec::new();
        let mut at = 0;
        for &cut in cuts.iter().chain([&text.len()]) {
            out.extend(redactor.push(&text[at..cut]));
            at = cut;
        }
        out.extend(redactor.finish());
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn a_secret_split_at_any_byte_is_redacted_and_the_rest_is_kept() {
        let text = format!("caf\u{e9} push {TOKEN} now\r\nnext\r\n");
        let whole = through(text.as_bytes(), &[]);
        assert!(!whole.contains(TOKEN) && whole.starts_with("caf\u{e9} push "));
        assert!(whole.ends_with(" now\r\nnext\r\n"), "{whole:?}");
        for cut in 0..text.len() {
            assert_eq!(through(text.as_bytes(), &[cut]), whole, "cut at {cut}");
        }
        let every: Vec<usize> = (1..text.len()).collect();
        assert_eq!(through(text.as_bytes(), &every), whole);
    }

    #[test]
    fn a_secret_across_the_cut_of_a_long_line_is_redacted() {
        for before in (HELD_MAX - TOKEN.len() - 2..HELD_MAX + 2)
            .chain(HELD_MAX - OVERLAP - TOKEN.len() - 2..HELD_MAX - OVERLAP + 2)
        {
            let text = format!("{} {TOKEN} {}", ".".repeat(before), "-".repeat(9000));
            let out = through(text.as_bytes(), &[]);
            assert!(!out.contains(&TOKEN[8..]), "{before} bytes before it");
            assert!(out.ends_with(&"-".repeat(9000)));
        }
    }

    #[test]
    fn text_with_no_secret_comes_back_as_it_was_whatever_its_shape() {
        let wide = "\u{4e16}\u{1f600}".repeat(6000);
        for text in [
            "plain\r\n\n\r\n  indented\n",
            "\x1b[2K\rprogress 1\rprogress 2\x1b[0m",
            "{\"b\": 1,  \"a\": [1, 2]}\r\n",
            wide.as_str(),
        ] {
            assert_eq!(through(text.as_bytes(), &[]), text);
            let cuts: Vec<usize> = (1..text.len()).step_by(977).collect();
            assert_eq!(through(text.as_bytes(), &cuts), text);
        }
    }

    #[test]
    fn a_private_key_is_left_out_however_it_is_cut_or_ended() {
        let body = "QUJDREVGR0hJSktMTU5PUFFSU1RVVldYWVo=\r\n".repeat(40);
        let key = format!("-----BEGIN RSA PRIVATE KEY-----\r\n{body}");
        let text = format!("a\r\n{key}-----END RSA PRIVATE KEY-----\r\nb\r\n");
        for cut in (0..text.len()).step_by(7) {
            let out = through(text.as_bytes(), &[cut]);
            assert_eq!(out, format!("a\r\n{KEY_REDACTED}\r\nb\r\n"), "cut at {cut}");
        }
        assert_eq!(
            through(key.as_bytes(), &[]),
            KEY_REDACTED,
            "the output ended inside the key"
        );
    }

    #[test]
    fn an_opening_line_with_no_key_after_it_does_not_silence_the_session() {
        let text = format!(
            "-----BEGIN PRIVATE KEY-----\r\n{}still here\r\n",
            "an ordinary line\r\n".repeat(4000)
        );
        let out = through(text.as_bytes(), &[]);
        assert!(out.starts_with(KEY_REDACTED));
        assert!(out.ends_with("still here\r\n"));
    }

    #[test]
    fn looking_at_what_is_held_changes_nothing() {
        let mut redactor = StreamRedactor::default();
        assert_eq!(redactor.push(b"one\r\n$ "), b"one\r\n");
        assert_eq!(redactor.held(), b"$ ");
        assert_eq!(redactor.held_len(), 2);
        assert_eq!(redactor.push(b"ls\r\n"), b"$ ls\r\n");
    }
}
